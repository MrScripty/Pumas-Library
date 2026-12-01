"""Where the build-time release attribution lives (never committed).

generate-notices.py writes one collection per profile under OUTPUT_ROOT; the
packaging, archive, smoke and metadata scripts read it from here.
check-attribution.cjs mirrors this location for the Electron and Node steps.
"""

from pathlib import Path

OUTPUT_ROOT = Path("build/release-attribution")
# "default" is the desktop/headless closure; "s3" adds the optional S3 reader
# and is the profile embedded in inference headless archives.
PROFILES = ("default", "s3")
NOTICES = "THIRD-PARTY-NOTICES.txt"
INVENTORY = "inventory.json"


def relative_directory(profile="default"):
    if profile not in PROFILES:
        raise ValueError(f"Unknown release attribution profile: {profile}")
    return OUTPUT_ROOT / profile


def directory(repository, profile="default"):
    return Path(repository) / relative_directory(profile)


def notices(repository, profile="default"):
    return directory(repository, profile) / NOTICES
