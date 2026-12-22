"""Generate a local WinGet draft for the exact release executable, after signing."""
from pathlib import Path
import argparse
import hashlib
import tomllib


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("setup", type=Path)
    args = parser.parse_args()
    binary = args.setup.resolve(strict=True)
    if binary.name != "Namedrop-Setup.exe":
        parser.error("Pass the release Namedrop-Setup.exe")
    version = tomllib.loads((Path(__file__).resolve().parents[1] / "Cargo.toml").read_text(
        encoding="utf-8"))["package"]["version"]
    digest = hashlib.sha256(binary.read_bytes()).hexdigest().upper()
    manifest = f"""PackageIdentifier: ericbust.Namedrop
PackageVersion: {version}
PackageLocale: en-US
Publisher: Namedrop
PackageName: Namedrop
License: MIT
ShortDescription: Name and coordinate Claude Code and Codex sessions in Rex and Herdr.
InstallerType: exe
Scope: user
ElevationRequirement: elevationProhibited
UpgradeBehavior: install
InstallerSwitches:
  Silent: --silent --install
  SilentWithProgress: --silent --install
AppsAndFeaturesEntries:
  - DisplayName: Namedrop
    Publisher: Namedrop
    ProductCode: Namedrop
Installers:
  - Architecture: x64
    InstallerUrl: https://github.com/ericbust/namedrop/releases/download/v{version}/Namedrop-Setup.exe
    InstallerSha256: {digest}
ManifestType: singleton
ManifestVersion: 1.6.0
"""
    output = binary.with_name(f"ericbust.Namedrop.{version}.yaml")
    output.write_text(manifest, encoding="utf-8", newline="\n")
    print(output)


if __name__ == "__main__":
    main()
