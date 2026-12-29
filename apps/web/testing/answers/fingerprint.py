"""Prints the fingerprint that a Mac app of this source has in its Info.plist (CL-1028). fingerprint.py FOLDER

FOLDER is an export of the commit, with apps/macos and Resources/AppIcon.icns. Its own stage.py says what counts, as when the app was built."""
import hashlib
from pathlib import Path
import plistlib
import sys

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(sys.argv[1]) / "apps/macos/scripts"))
import stage  # noqa: E402

print(hashlib.sha256(plistlib.dumps(stage.sources(), sort_keys=True)).hexdigest())
