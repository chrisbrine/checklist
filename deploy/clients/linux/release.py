#!/usr/bin/env python3
"""Capture the Linux CLI build inputs and verify the read-only release payload."""

import argparse
import hashlib
import io
from pathlib import Path
import re
import stat
import struct
import subprocess
import tarfile


CLIENT = Path('deploy/clients/linux')
RECIPE = ('Dockerfile', 'apk-amd64.sha256')
INPUTS = ('server/Cargo.toml', 'server/Cargo.lock', 'server/rust-toolchain.toml',
          'server/crates', 'server/.sqlx')
HEX_DIGEST = re.compile(r'[0-9a-f]{64}')
ELF_HEADER = struct.Struct('<16sHHIQQQIHHHHHH')
PROGRAM_HEADER = struct.Struct('<IIQQQQQQ')
DYNAMIC_ENTRY = struct.Struct('<qQ')


def digest(path):
    checksum = hashlib.sha256()
    with path.open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            checksum.update(chunk)
    return checksum.hexdigest()


def add_input(archive, path, name):
    if path.resolve(strict=True) != path or not path.is_file():
        raise ValueError(f'expected a regular source file at {path}')
    content = path.read_bytes()
    member = tarfile.TarInfo(name)
    member.size = len(content)
    member.mode = 0o755 if path.stat().st_mode & stat.S_IXUSR else 0o644
    archive.addfile(member, io.BytesIO(content))


def capture(root, output):
    root = root.resolve(strict=True)
    names = subprocess.check_output(
        ['git', '-C', str(root), 'ls-files', '-z', '--cached', '--others',
         '--exclude-standard', '--', *INPUTS]
    ).decode('utf-8').split('\0')
    for required in (*INPUTS[:3], 'server/crates/checklist-cli/Cargo.toml'):
        if required not in names or not (root / required).is_file():
            raise ValueError(f'missing required CLI build input {required}')
    with tarfile.open(output, mode='x', format=tarfile.PAX_FORMAT) as archive:
        for name in RECIPE:
            add_input(archive, root / CLIENT / name, name)
        for name in sorted(set(names) - {''}):
            path = root / name
            if path.is_symlink() or path.exists():
                add_input(archive, path, name)
    return digest(output)


def context_lock_digest(archive, name):
    lock = archive.getmember(name)
    if not lock.isfile():
        raise ValueError(f'expected a regular {name} in the build context')
    with archive.extractfile(lock) as stream:
        return hashlib.sha256(stream.read()).hexdigest()


def check_dynamic_section(stream, offset, size):
    if size < DYNAMIC_ENTRY.size or size % DYNAMIC_ENTRY.size:
        raise ValueError('invalid ELF dynamic section')
    stream.seek(offset)
    for _ in range(size // DYNAMIC_ENTRY.size):
        tag, _ = DYNAMIC_ENTRY.unpack(stream.read(DYNAMIC_ENTRY.size))
        if tag == 1:  # DT_NEEDED
            raise ValueError('CLI requires a shared library')
        if tag == 0:  # DT_NULL
            return
    raise ValueError('unterminated ELF dynamic section')


def check_static_elf(path):
    with path.open('rb') as stream:
        length = stream.seek(0, io.SEEK_END)
        stream.seek(0)
        if length < ELF_HEADER.size:
            raise ValueError('CLI ELF header is truncated')
        (identity, kind, machine, version, entry, offset, _, _, headsize,
         phsize, count, _, _, _) = ELF_HEADER.unpack(stream.read(ELF_HEADER.size))
        if identity[:7] != b'\x7fELF\x02\x01\x01' or kind not in (2, 3) or machine != 62 or version != 1:
            raise ValueError('CLI must be a little-endian x86-64 ELF executable')
        if (phsize != PROGRAM_HEADER.size or headsize != ELF_HEADER.size or not entry
                or not 0 < count < 65535 or offset < headsize or offset + phsize * count > length):
            raise ValueError('invalid ELF executable program headers')
        stream.seek(offset)
        headers = stream.read(phsize * count)
        dynamic = None
        found_entry = False
        for kind, flags, offset, address, _, size, memory_size, _ in PROGRAM_HEADER.iter_unpack(headers):
            if offset + size > length:
                raise ValueError('ELF program segment extends beyond the CLI file')
            if kind == 1:  # PT_LOAD
                if size > memory_size:
                    raise ValueError('invalid ELF load segment')
                found_entry |= bool(flags & 1 and address <= entry < address + size)
            if kind == 3:  # PT_INTERP
                raise ValueError('CLI depends on a dynamic interpreter')
            if kind == 2:  # PT_DYNAMIC
                if dynamic is not None:
                    raise ValueError('duplicate ELF dynamic section')
                dynamic = (offset, size)
        if not found_entry:
            raise ValueError('ELF entry point is outside executable file data')
        if dynamic is not None:
            check_dynamic_section(stream, *dynamic)


def verify(release, context, pinned_digest):
    if not HEX_DIGEST.fullmatch(pinned_digest):
        raise ValueError('expected a lowercase SHA-256 CLI pin')
    context_digest = digest(context)
    with tarfile.open(context, mode='r:') as archive:
        lock_digest = context_lock_digest(archive, 'server/Cargo.lock')
        apk_digest = context_lock_digest(archive, 'apk-amd64.sha256')
    modes = {'checklist': 0o555, 'SHA256SUMS': 0o444, 'provenance.txt': 0o444}
    if release.is_symlink() or {entry.name for entry in release.iterdir()} != modes.keys():
        raise ValueError('expected only the CLI and its two receipts in a release directory')
    for name, mode in modes.items():
        actual = (release / name).lstat().st_mode
        if not stat.S_ISREG(actual) or stat.S_IMODE(actual) != mode:
            raise ValueError(f'expected regular file {name} with mode {mode:04o}')
    actual_digest = digest(release / 'checklist')
    if pinned_digest != actual_digest:
        raise ValueError('CLI failed the independent digest pin')
    if (release / 'SHA256SUMS').read_text() != f'{actual_digest}  checklist\n':
        raise ValueError('CLI failed the release checksum')
    check_static_elf(release / 'checklist')
    expected = (rf'context_sha256={context_digest}\n'
                rf'cargo_lock_sha256={lock_digest}\n'
                rf'apk_lock_sha256={apk_digest}\n'
                r'rust_target=x86_64-unknown-linux-musl\n'
                r'rustc=rustc 1\.96\.0 [^\n]+\n')
    if not re.fullmatch(expected, (release / 'provenance.txt').read_text()):
        raise ValueError('release provenance does not match the build inputs and target')
    return actual_digest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command', required=True)
    snapshot = commands.add_parser('capture')
    snapshot.add_argument('root', type=Path)
    snapshot.add_argument('output', type=Path)
    inspection = commands.add_parser('verify')
    inspection.add_argument('release', type=Path)
    inspection.add_argument('context', type=Path)
    inspection.add_argument('--binary-sha256', required=True)
    args = parser.parse_args()
    try:
        if args.command == 'capture':
            print(capture(args.root, args.output))
        else:
            print(verify(args.release, args.context, args.binary_sha256))
    except (OSError, ValueError, KeyError, struct.error, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f'{error}\n')


if __name__ == '__main__':
    main()
