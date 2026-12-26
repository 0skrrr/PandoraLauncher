#!/bin/bash
set -e

if [ -z "$1" ]; then
    echo "Missing version argument"
    exit 1
fi

version=${1#v}
export PANDORA_RELEASE_VERSION=$version

# What the downloads are called, the release names them the same way
download_name=${RELEASE_NAME:-PandoraLauncher}
downloads=${GITHUB_REPOSITORY_URL:-https://github.com/Moulberry/PandoraLauncher}/releases/download/v$version/${download_name// /-}

cargo build --release --frozen --target aarch64-apple-darwin
cargo build --release --frozen --target x86_64-apple-darwin

strip target/aarch64-apple-darwin/release/pandora_launcher
strip target/x86_64-apple-darwin/release/pandora_launcher

mkdir -p dist

lipo -create -output dist/PandoraLauncher-macOS-Universal target/x86_64-apple-darwin/release/pandora_launcher target/aarch64-apple-darwin/release/pandora_launcher

cargo install cargo-packager
package() {
env -u CARGO_PACKAGER_SIGN_PRIVATE_KEY cargo packager --config '{'\
'  "name": "pandora-launcher",'\
'  "outDir": "./dist",'\
'  "formats": ["dmg", "app"],'\
'  "productName": "PandoraLauncher",'\
'  "version": "'"$version"'",'\
'  "identifier": "com.moulberry.pandoralauncher",'\
'  "resources": [],'\
'  "authors": ["Moulberry"],'\
'  "binaries": [{ "path": "PandoraLauncher-macOS-Universal", "main": true }],'\
'  "icons": ["package/mac.icns"],'\
'  "macos": {"signingIdentity": "-", "entitlements": "package/mac/entitlements.plist", "infoPlistPath": "package/mac/Info.plist"}'\
'}'
}

# macOS sometimes keeps the new disk image busy for longer than the packager waits
for attempt in 1 2 3; do
    package && break
    [ "$attempt" = 3 ] && exit 1
    sleep 30
    hdiutil detach -force /Volumes/PandoraLauncher || true
    rm -f dist/rw.*.dmg
done

# Without a complete signature macOS calls the downloaded app damaged
codesign --verify --deep --strict dist/PandoraLauncher.app

mv -f dist/PandoraLauncher-macOS-Universal dist/PandoraLauncher-macOS-Universal-Portable
mv -f dist/PandoraLauncher*.dmg dist/PandoraLauncher.dmg
# Without the ._ files that macOS adds, which would end up in the app and break its signature
COPYFILE_DISABLE=1 tar --uid 0 --gid 0 --uname root --gname wheel -czf dist/PandoraLauncher.app.tar.gz -C dist PandoraLauncher.app
rm -r dist/PandoraLauncher.app

# Unpacked with something else than the tar of macOS, like Pandora does when it updates itself
unpacked=$(mktemp -d)
python3 -m tarfile -e dist/PandoraLauncher.app.tar.gz "$unpacked"
codesign --verify --deep --strict "$unpacked/PandoraLauncher.app"
rm -r "$unpacked"

if [[ -n "$CARGO_PACKAGER_SIGN_PRIVATE_KEY" ]]; then
    cargo packager signer sign dist/PandoraLauncher-macOS-Universal-Portable
    cargo packager signer sign dist/PandoraLauncher.dmg
    cargo packager signer sign dist/PandoraLauncher.app.tar.gz

    echo "{
    \"version\": \"$version\",
    \"downloads\": {
        \"universal\": {
            \"executable\": {
                \"download\": \"$downloads-macOS-Universal-Portable\",
                \"size\": $(wc -c < dist/PandoraLauncher-macOS-Universal-Portable),
                \"sha1\": \"$(sha1sum dist/PandoraLauncher-macOS-Universal-Portable | cut -d ' ' -f 1)\",
                \"sig\": \"$(cat dist/PandoraLauncher-macOS-Universal-Portable.sig)\"
            },
            \"app\": {
                \"download\": \"$downloads.app.tar.gz\",
                \"size\": $(wc -c < dist/PandoraLauncher.app.tar.gz),
                \"sha1\": \"$(sha1sum dist/PandoraLauncher.app.tar.gz | cut -d ' ' -f 1)\",
                \"sig\": \"$(cat dist/PandoraLauncher.app.tar.gz.sig)\"
            }
        }
    }
}" > dist/update_manifest_macos.json

    rm dist/*.sig
fi
