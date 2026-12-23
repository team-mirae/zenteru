#!/bin/sh
# Tests for install.sh, against a made-up release in a scratch folder.
#
#   scripts/test_install.sh [path/to/install.sh]
#
# Nothing here touches the network, /Applications, your home folder or launch
# services: curl is a stub that hands out the made-up release, and every run
# of the installer gets ZENTERU_APP_DIR, ZENTERU_BIN_DIR and HOME inside the
# scratch folder (a fresh mktemp -d, removed at the end). `cargo test` runs
# this (crates/zenteru-app/src/update.rs).
set -eu

root="$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)"
installer="${1:-$root/install.sh}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
checks=0
fails=0

# check WHAT COMMAND…: COMMAND must succeed.
check() {
    what="$1"
    shift
    checks=$((checks + 1))
    if ! "$@" >/dev/null 2>&1; then
        fails=$((fails + 1))
        echo "FAIL: $what"
        [ ! -f "$dir/out" ] || sed 's/^/    | /' "$dir/out"
    fi
}
only_the_app() { [ "$(ls -A "$1/Applications")" = "zenteru.app" ]; }
is_new() { [ ! -e "$1/Applications/zenteru.app/Contents/old-marker" ] && [ -x "$1/Applications/zenteru.app/Contents/MacOS/zenteru" ]; }
is_old() { [ -f "$1/Applications/zenteru.app/Contents/old-marker" ] && [ ! -e "$1/Applications/zenteru.app/Contents/half-copied" ]; }
says() { grep -q -- "$1" "$dir/out"; }

# release DIR VERSION [BODY]: DIR gets the zip and checksum of a signed
# zenteru.app whose "binary" is a shell script (BODY, or one that prints
# VERSION the way zenteru --version ends).
release() {
    app="$1/src/zenteru.app"
    mkdir -p "$app/Contents/MacOS"
    cat >"$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>org.mirae.zenteru.install-test</string>
<key>CFBundleName</key><string>zenteru-install-test</string>
<key>CFBundleExecutable</key><string>zenteru</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$2</string>
</dict></plist>
EOF
    printf '#!/bin/sh\n%s\n' "${3:-echo \"zenteru test $2\"}" >"$app/Contents/MacOS/zenteru"
    chmod 755 "$app/Contents/MacOS/zenteru"
    codesign --force --sign - "$app" 2>/dev/null
    pack "$1"
}
pack() {
    rm -f "$1/zenteru-macos-universal.zip"
    (cd "$1/src" && ditto -c -k --sequesterRsrc --keepParent zenteru.app ../zenteru-macos-universal.zip)
    (cd "$1" && shasum -a 256 zenteru-macos-universal.zip >zenteru-macos-universal.zip.sha256)
}

# old_app CASE: an installed zenteru.app from before, with a file to tell it by.
old_app() {
    mkdir -p "$work/$1/Applications/zenteru.app/Contents/MacOS"
    echo old >"$work/$1/Applications/zenteru.app/Contents/old-marker"
}

# stub DIR NAME: a stand-in for the command NAME, its script on stdin; put
# DIR first on a run's PATH to use it.
stub() {
    mkdir -p "$work/$1"
    cat >"$work/$1/$2"
    chmod 755 "$work/$1/$2"
}

# install CASE RELEASE [VAR=value…]: run the installer the way curl … | sh
# does (the script on stdin). Its output lands in $dir/out, its exit status
# in $status.
install() {
    dir="$work/$1"
    rel="$2"
    shift 2
    mkdir -p "$dir/home"
    status=0
    env PATH="$work/bin:$PATH" HOME="$dir/home" RELEASE="$rel" CURL_LOG="$dir/curl.log" \
        ZENTERU_APP_DIR="$dir/Applications" ZENTERU_BIN_DIR="$dir/bin" ZENTERU_NO_REGISTER=1 "$@" \
        sh <"${script:-$installer}" >"$dir/out" 2>&1 || status=$?
}

# curl: "downloads" the address's last part from $RELEASE.
stub bin curl <<'EOF'
#!/bin/sh
echo "$*" >>"$CURL_LOG"
out=""
url=""
while [ $# -gt 0 ]; do
    case "$1" in
        -o) out="$2"; shift ;;
        https://*) url="$1" ;;
    esac
    shift
done
if [ -z "$out" ] || [ ! -f "$RELEASE/${url##*/}" ]; then
    echo "curl: (22) The requested URL returned error: 404" >&2
    exit 22
fi
cp "$RELEASE/${url##*/}" "$out"
EOF

good="$work/release-good"
release "$good" 9.9.9

# A first install, the same again over it, and an update.
install fresh "$good"
check "a first install succeeds" [ "$status" -eq 0 ]
check "a first install puts the app in place" is_new "$dir"
check "a first install leaves nothing else behind" only_the_app "$dir"
check "the command is linked to the app" [ "$(readlink "$dir/bin/zenteru")" = "$dir/Applications/zenteru.app/Contents/MacOS/zenteru" ]
check "the installed version is reported" says "installed zenteru test 9.9.9"
install fresh "$good"
check "installing over the same version succeeds" [ "$status" -eq 0 ]
check "installing over the same version leaves nothing else behind" only_the_app "$dir"

old_app update
install update "$good" ZENTERU_VERSION=v9.9.9
check "an update succeeds" [ "$status" -eq 0 ]
check "an update replaces the old app" is_new "$dir"
check "an update leaves nothing else behind" only_the_app "$dir"

# What must stop an install, each time with the old app left as it was.
bad="$work/release-bad-sum"
mkdir -p "$bad"
cp "$good/zenteru-macos-universal.zip" "$bad/"
echo "0000000000000000000000000000000000000000000000000000000000000000  zenteru-macos-universal.zip" >"$bad/zenteru-macos-universal.zip.sha256"
old_app bad-sum
install bad-sum "$bad"
check "a wrong checksum stops the install" [ "$status" -ne 0 ]
check "a wrong checksum keeps the old app" is_old "$dir"
check "a wrong checksum leaves nothing else behind" only_the_app "$dir"

tampered="$work/release-tampered"
release "$tampered" 9.9.9
echo 'echo tampered' >>"$tampered/src/zenteru.app/Contents/MacOS/zenteru"
pack "$tampered"
old_app tampered
install tampered "$tampered"
check "a broken signature stops the install" [ "$status" -ne 0 ]
check "a broken signature keeps the old app" is_old "$dir"
check "a broken signature leaves nothing else behind" only_the_app "$dir"

# A download of the installer itself that stops part-way runs nothing.
size=$(wc -c <"$installer")
for part in 2 3 4 5 6 7 8 9; do
    head -c $((size * part / 10)) "$installer" >"$work/cut.sh"
    script="$work/cut.sh"
    install "cut-$part" "$good"
    check "an installer cut at $part/10 fails" [ "$status" -ne 0 ]
    check "an installer cut at $part/10 does nothing" [ ! -e "$dir/Applications" ]
    check "an installer cut at $part/10 downloads nothing" [ ! -e "$dir/curl.log" ]
done
script=""

# Downloads: a tag that is a tag, a checksum that is a checksum.
for tag in "../../../evil/repo/releases/download/v1" "v1/../../x" "1.2.3" 'v1.2.3;x'; do
    install bad-tag "$good" ZENTERU_VERSION="$tag"
    check "ZENTERU_VERSION=$tag is refused" [ "$status" -ne 0 ]
    check "ZENTERU_VERSION=$tag downloads nothing" [ ! -e "$dir/curl.log" ]
done

# shasum that fails without a word (a broken perl, say), and a release
# whose checksum file is empty: "" = "" must not pass for a match.
stub nosum shasum <<'EOF'
#!/bin/sh
exit 1
EOF
empty="$work/release-empty-sum"
mkdir -p "$empty"
cp "$good/zenteru-macos-universal.zip" "$empty/"
: >"$empty/zenteru-macos-universal.zip.sha256"
old_app empty-sum
install empty-sum "$empty" PATH="$work/nosum:$work/bin:$PATH"
check "an empty checksum and a failed shasum are not a match" [ "$status" -ne 0 ]
check "an empty checksum and a failed shasum keep the old app" is_old "$dir"

# The old app stays whole and in place until the new one is known good.
dead="$work/release-dead"
release "$dead" 9.9.9 'exit 1'
old_app dead
install dead "$dead"
check "a zenteru that cannot run stops the install" [ "$status" -ne 0 ]
check "a zenteru that cannot run keeps the old app" is_old "$dir"
check "a zenteru that cannot run leaves nothing else behind" only_the_app "$dir"

old_app other-version
install other-version "$good" ZENTERU_VERSION=v1.2.3
check "a release that holds another version stops the install" [ "$status" -ne 0 ]
check "a release that holds another version keeps the old app" is_old "$dir"
check "a release that holds another version leaves nothing else behind" only_the_app "$dir"

# ditto whose copy into the applications folder fails half-way.
stub nocopy ditto <<'EOF'
#!/bin/sh
[ "$1" != -x ] || exec /usr/bin/ditto "$@"
mkdir -p "$2/Contents"
echo half >"$2/Contents/half-copied"
exit 1
EOF
old_app no-copy
install no-copy "$good" PATH="$work/nocopy:$work/bin:$PATH"
check "a copy that fails stops the install" [ "$status" -ne 0 ]
check "a copy that fails keeps the old app" is_old "$dir"
check "a copy that fails leaves nothing else behind" only_the_app "$dir"

# ditto whose copy is cut short by a hangup, as when the terminal is closed.
stub hup ditto <<'EOF'
#!/bin/sh
[ "$1" != -x ] || exec /usr/bin/ditto "$@"
mkdir -p "$2/Contents"
echo half >"$2/Contents/half-copied"
kill -HUP "$PPID"
sleep 1
exit 1
EOF
old_app hangup
install hangup "$good" PATH="$work/hup:$work/bin:$PATH"
check "a hangup during the copy stops the install" [ "$status" -ne 0 ]
check "a hangup during the copy keeps the old app" is_old "$dir"
check "a hangup during the copy leaves nothing else behind" only_the_app "$dir"

# mv that cannot put the new app in place.
stub noswap mv <<'EOF'
#!/bin/sh
case "$1" in
    */.zenteru-install.*/zenteru.app) exit 1 ;;
esac
exec /bin/mv "$@"
EOF
old_app no-swap
install no-swap "$good" PATH="$work/noswap:$work/bin:$PATH"
check "a new app that cannot be moved in stops the install" [ "$status" -ne 0 ]
check "a new app that cannot be moved in puts the old app back" is_old "$dir"
check "a new app that cannot be moved in leaves nothing else behind" only_the_app "$dir"

# mv after which the installer is told to stop: the old app is out, the new
# one not yet in.
stub term mv <<'EOF'
#!/bin/sh
/bin/mv "$@" || exit 1
case "$2" in
    *.old) kill -TERM "$PPID" ;;
esac
EOF
old_app between
install between "$good" PATH="$work/term:$work/bin:$PATH"
check "a stop between the two renames ends the install" [ "$status" -ne 0 ]
check "a stop between the two renames puts the old app back" is_old "$dir"
check "a stop between the two renames leaves nothing else behind" only_the_app "$dir"

# A relative ZENTERU_APP_DIR still gives a link that works from anywhere.
mkdir -p "$work/relative"
(cd "$work/relative" && install relative "$good" ZENTERU_APP_DIR=Applications)
dir="$work/relative"
check "the link is absolute for a relative ZENTERU_APP_DIR" [ "$(readlink "$dir/bin/zenteru")" = "$dir/Applications/zenteru.app/Contents/MacOS/zenteru" ]

if [ "$fails" -ne 0 ]; then
    echo "$fails of $checks checks failed"
    exit 1
fi
echo "ok: $checks checks"
