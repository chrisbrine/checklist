"""Ed25519 with raw public-key pins and PKCS#8 PEM signing keys."""
import base64
import hashlib
import json
import os
import re
import subprocess
from contextlib import ExitStack
from pathlib import Path

try:
    from cryptography.exceptions import InvalidSignature
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
except ImportError:
    serialization = None


def require(condition, message):
    if not condition:
        raise ValueError(message)


def canonical(value):
    return (json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False,
                       allow_nan=False) + "\n").encode()


def decode(data):
    require(len(data) <= 65536, "oversized metadata")
    value = json.loads(data.decode("utf-8"))
    require(type(value) is dict and canonical(value) == data, "noncanonical metadata")
    return value


def fields(obj, expected):
    require(type(obj) is dict and obj.keys() == set(expected), "unexpected or missing fields")


def matches(value, pattern):
    require(isinstance(value, str) and re.fullmatch(pattern, value), "invalid metadata value")


def key_name(value):
    matches(value, r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}")


def openssl(args, key, **inputs):
    # OpenSSL 3.0 needs a seekable message for Ed25519 one-shot operations.
    # Pass the key through stdin. Neither the key nor its environment goes to disk.
    with ExitStack() as stack:
        descriptors = []
        for option, payload in inputs.items():
            fd = os.memfd_create("release")
            stack.callback(os.close, fd)
            descriptors.append(fd)
            os.write(fd, payload)
            os.lseek(fd, 0, os.SEEK_SET)
            args.extend(["-" + option, f"/proc/self/fd/{fd}"])
        proc = subprocess.run(["openssl", *args], input=key, capture_output=True,
                              env={"PATH": os.environ.get("PATH", os.defpath)}, pass_fds=descriptors)
    require(proc.returncode == 0, "OpenSSL Ed25519 operation failed")
    return proc.stdout


SPKI = bytes.fromhex("302a300506032b6570032100")


def sign_bytes(pem, payload):
    if serialization:
        key = serialization.load_pem_private_key(pem, password=None)
        require(isinstance(key, Ed25519PrivateKey), "expected Ed25519")
        public = key.public_key().public_bytes(serialization.Encoding.Raw,
                                               serialization.PublicFormat.Raw)
        return public, key.sign(payload)
    der = openssl(["pkey", "-pubout", "-outform", "DER", "-passin", "pass:"], pem)
    require(len(der) == 44 and der.startswith(SPKI), "expected Ed25519")
    args = ["pkeyutl", "-sign", "-rawin", "-inkey", "/dev/stdin", "-passin", "pass:"]
    return der[len(SPKI):], openssl(args, pem, **{"in": payload})


def verify_bytes(public, payload, signature):
    if serialization:
        try:
            Ed25519PublicKey.from_public_bytes(public).verify(signature, payload)
        except InvalidSignature as error:
            raise ValueError("bad Ed25519 signature") from error
    else:
        args = ["pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                "-inkey", "/dev/stdin"]
        openssl(args, SPKI + public, sigfile=signature, **{"in": payload})


def sign_document(document, pem):
    key_id = document["signing_key_id"]
    key_name(key_id)
    public, signature = sign_bytes(pem, canonical(document))
    return canonical(dict(key_id=key_id, fingerprint=hashlib.sha256(public).hexdigest(),
                          signature=signature.hex()))


def authenticate(payload, detached, pins):
    doc, envelope = decode(payload), decode(detached)
    fields(envelope, ("key_id", "fingerprint", "signature"))
    key_id = doc.get("signing_key_id")
    key_name(key_id)
    require(key_id == envelope["key_id"] and key_id in pins, "untrusted signing key")
    matches(pins[key_id], "[0-9a-f]{64}")
    public = bytes.fromhex(pins[key_id])
    require(hashlib.sha256(public).hexdigest() == envelope["fingerprint"], "wrong fingerprint")
    matches(envelope["signature"], "[0-9a-f]{128}")
    verify_bytes(public, payload, bytes.fromhex(envelope["signature"]))
    return doc


def read_key(path, variable="CHECKLIST_RELEASE_SIGNING_KEY_B64"):
    if path:
        return path.read_bytes()
    return base64.b64decode(os.environ[variable], validate=True)


def signing_options(parser):
    parser.add_argument("--signing-key-id", required=True)
    parser.add_argument("--signing-key-file", type=Path)
