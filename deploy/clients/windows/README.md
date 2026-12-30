# Windows operator tools

Use the [channel updater](../../../docs/auto-update.md) with 64-bit Python
3.11+ and cryptography. This updates the two native operator programs.
The container broker runs under Linux and uses its own Linux timer and state.

1. Keep the reviewed updater tree, Python, pins, installation and config
   writable only by the installing account and administrators. Use a local
   NTFS volume. Set target to `windows-amd64` and root to the directory
   containing both installed executables. Create a separate managed Trash
   directory on the same volume. Seed both floors and an empty
   `.sessions.lock` as described in the guide.
2. For a local, non-resident operator install, set `hook` to the absolute
   Python path, `-IB`, the absolute path of [gate.py](gate.py) and the
   absolute path of a protected six-digit server migration receipt. Keep
   the receipt synchronized with the server's verified state. For a service
   use a dedicated admission and readiness hook instead.
3. Change launch shortcuts to `python -IB ...\session.py ROOT checklist
   ARGS...` and likewise for `checklist-relay`. A foreground session holds
   a shared Windows file handle until its child exits. Exit 75 means retry.
4. Run one authorized check manually. To schedule checks as the same user,
   run `.\register-update.ps1 -Python $python -Config $settings`. Inspect
   with `Get-ScheduledTaskInfo -TaskName 'Checklist channel update'`.
   Pause with `Disable-ScheduledTask -TaskName 'Checklist channel update'`.

The updater checks both process names and takes an exclusive session handle.
Each old NTFS inode remains linked as `.old` before replacement. A sharing
violation on either file rolls the pair back and defers the attempt. Health
runs the CLI version and relay help commands. Old files are retired to managed
Trash only after both checks succeed. Never close another user's program to
force a swap.
