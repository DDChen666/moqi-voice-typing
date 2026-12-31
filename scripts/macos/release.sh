#!/bin/zsh
# Build a signed macOS release of Moqi: the .dmg for new installs, the
# .app.tar.gz the updater downloads, its signature, and the darwin-aarch64
# entry of latest.json. Uploads nothing; publishing the GitHub Release is a
# manual step (docs/發布新版.md).
#
#   scripts/macos/release.sh --notes "這一版改了什麼" \
#     [--latest path/to/windows/latest.json]
#
# Always signed with "Moqi Release" (scripts/signing_identity.sh): macOS ties
# the user's permissions to the certificate, so another one makes everybody
# grant them again. 1.3.0 went out signed with a development certificate.
#
# The .dmg and the .tar.gz are made here from a copy on the system disk, not
# by Tauri: built on exFAT, Tauri's leave the app readable by its owner only
# (700, as in 1.3.0), and its DMG step needs permission to control Finder.
#
# --latest merges the macOS entry into the latest.json the Windows release
# made, so both platforms share one file (the app reads only one).
# The updater key lives outside the repository (default
# ~/.moqi-signing/moqi-updater.key). Never commit it.
set -euo pipefail

notes=""
key="$HOME/.moqi-signing/moqi-updater.key"
latest_in=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --notes) notes="$2"; shift 2 ;;
    --key) key="$2"; shift 2 ;;
    --latest) latest_in="$2"; shift 2 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

root="${0:A:h:h:h}"
cd "$root"
[[ -f "$key" ]] || { echo "Updater key not found: $key" >&2; exit 1; }
identity="Moqi Release"
# SHA-1 of that certificate. A name alone proves nothing: on another Mac the
# script below would make a new certificate with the same name.
certificate="6687270095d460ba2a3a2d076cd1e666d4d99502"
sh scripts/signing_identity.sh "$identity" >/dev/null
bun run tauri build --no-bundle

version=$(python3 -c "import json;print(json.load(open('src-tauri/tauri.conf.json'))['version'])")

# Bundled on the system disk: on exFAT macOS keeps extended attributes in
# "._" files, and Tauri's step that removes them fails.
work=$(mktemp -d)
stage=$(mktemp -d)
chmod 755 "$stage" # mktemp makes it 700; it becomes the disk image's root
trap 'rm -rf "$stage" "$work"' EXIT
mkdir -p "$work/release"
ditto --norsrc --noextattr src-tauri/target/release/handy "$work/release/handy"
APPLE_SIGNING_IDENTITY="$identity" CARGO_TARGET_DIR="$work" \
  bun run tauri bundle --bundles app
app="$stage/Moqi.app"
ditto --norsrc --noextattr "$work/release/bundle/macos/Moqi.app" "$app"
chmod -R u+rwX,go+rX "$app"
codesign --verify --deep --strict "$app"
requirement=$(codesign -d -r- "$app" 2>&1)
[[ "$requirement" == *"certificate leaf = H\"$certificate\""* ]] || {
  echo "Not signed with the certificate 1.0.0 went out with: $requirement" >&2; exit 1; }
[[ "$(stat -f %Lp "$app/Contents/MacOS/handy")" == 755 ]] || {
  echo "Wrong permissions on the executable." >&2; exit 1; }

out="$root/dist-release"
mkdir -p "$out"
update_name="Moqi_${version}_aarch64.app.tar.gz"
dmg="$out/Moqi_${version}_aarch64.dmg"

# The updater's archive first: the Applications link belongs to the .dmg only.
COPYFILE_DISABLE=1 tar -czf "$out/$update_name" -C "$stage" Moqi.app
# The signer reads the key file itself: it is never printed or copied.
bun run tauri signer sign --private-key-path "$key" \
  --password "${MOQI_RELEASE_KEY_PASSWORD-}" "$out/$update_name" >/dev/null
[[ -f "$out/$update_name.sig" ]] || { echo "No updater signature." >&2; exit 1; }

ln -s /Applications "$stage/Applications"
rm -f "$dmg"
hdiutil create -volname Moqi -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$dmg" >/dev/null
hdiutil verify "$dmg" >/dev/null

python3 - "$out" "$version" "$notes" "$update_name" "$latest_in" <<'EOF'
import datetime, json, os, sys
out, version, notes, name, latest_in = sys.argv[1:6]
if latest_in:
    latest = json.load(open(latest_in, encoding="utf-8-sig"))
    if latest.get("version") != version:
        sys.exit(f"{latest_in} is for {latest.get('version')}, this build is {version}")
else:
    latest = {
        "version": version,
        "notes": notes,
        "pub_date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": {},
    }
latest.setdefault("platforms", {})["darwin-aarch64"] = {
    "signature": open(os.path.join(out, name + ".sig")).read().strip(),
    "url": f"https://github.com/DDChen666/moqi-voice-typing/releases/download/v{version}/{name}",
}
with open(os.path.join(out, "latest.json"), "w", encoding="utf-8") as f:
    json.dump(latest, f, ensure_ascii=False, indent=2)
print("platforms in latest.json:", ", ".join(latest["platforms"]))
EOF

echo "Release files in $out:"
ls -1 "$out"
