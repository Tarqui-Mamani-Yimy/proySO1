#!/bin/sh
# Local end-to-end check of scripts/package.sh and install.sh (odd/tasks/packaging.md).
# Packages the release binaries into a scratch directory, installs both packages
# from it through install.sh (BASE_URL=file://...), runs the installed commands,
# and checks the refusal paths. SKIP_BUILD=1 reuses existing release binaries.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
SCRATCH=$(mktemp -d)
trap 'rm -rf "$SCRATCH"' EXIT INT TERM
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$ROOT/crates/shell/Cargo.toml" | head -n 1)
TARGET=$(rustc -vV | sed -n 's/^host: //p')
DIST=$SCRATCH/dist
failures=0

check() {
    if eval "$2"; then
        echo "ok   - $1"
    else
        echo "FAIL - $1"
        failures=$((failures + 1))
    fi
}

OUT=$DIST VERSION=$VERSION sh "$ROOT/scripts/package.sh" >/dev/null

for pkg in shellux nulix; do
    tar -tzf "$DIST/$pkg-$VERSION-$TARGET.tar.gz" | sed "s|^$pkg-$VERSION-$TARGET/||" | grep -v '/$' | grep -v '^$' |
        LC_ALL=C sort > "$SCRATCH/$pkg.list"
done
check "shellux tarball contents" \
    "[ \"\$(tr '\n' ' ' < $SCRATCH/shellux.list)\" = 'LICENSE LICENSE-epsh README.md bin/epsh bin/shellux ' ]"
check "nulix tarball contents" \
    "[ \"\$(tr '\n' ' ' < $SCRATCH/nulix.list)\" = 'LICENSE README.md bin/nulix bin/nulix-server bin/nulixctl nulix.conf.example share/applications/nulix.desktop share/icons/hicolor/scalable/apps/nulix.svg ' ]"
check "checksum files match" \
    "(cd $DIST && for f in *.sha256; do want=\$(cut -d ' ' -f 1 \$f); got=\$( (sha256sum \${f%.sha256} 2>/dev/null || shasum -a 256 \${f%.sha256}) | cut -d ' ' -f 1); [ \"\$want\" = \"\$got\" ] || exit 1; done)"

install_pkg() {
    PACKAGE=$1 VERSION=$VERSION PREFIX=$2 BASE_URL=file://$3 sh "$ROOT/install.sh"
}

PREFIX=$SCRATCH/prefix
check "install shellux" "install_pkg shellux $PREFIX $DIST > $SCRATCH/shellux.log 2>&1"
check "installed shellux runs" "[ \"\$($PREFIX/bin/shellux -c 'echo \$((6*7))')\" = 42 ]"
check "installed epsh runs" "[ \"\$($PREFIX/bin/epsh -c 'echo ok')\" = ok ]"
check "install nulix" "install_pkg nulix $PREFIX $DIST > $SCRATCH/nulix.log 2>&1"
for bin in nulix nulix-server nulixctl; do
    check "installed $bin --help" "$PREFIX/bin/$bin --help > /dev/null 2>&1"
done
DESKTOP=$PREFIX/share/applications/nulix.desktop
check "nulix appears in the applications menu" \
    "[ -f $DESKTOP ] && grep -qx 'Icon=nulix' $DESKTOP && grep -qx 'StartupWMClass=nulix' $DESKTOP"
check "menu entry runs the installed binary by its absolute path" \
    "grep -qx 'Exec=$PREFIX/bin/nulix' $DESKTOP && grep -qx 'Exec=$PREFIX/bin/nulix up' $DESKTOP"
check "nulix icon is installed" "[ -f $PREFIX/share/icons/hicolor/scalable/apps/nulix.svg ]"
check "install reports the menu entry" "grep -q 'applications menu' $SCRATCH/nulix.log"
SPACED="$SCRATCH/with space"
check "install into a prefix with a space" "install_pkg nulix '$SPACED' $DIST > $SCRATCH/spaced.log 2>&1"
check "a spaced prefix is quoted in the menu entry" \
    "grep -qx 'Exec=\"$SPACED/bin/nulix\"' '$SPACED/share/applications/nulix.desktop'"

# A tampered checksum installs nothing.
cp -R "$DIST" "$SCRATCH/bad"
echo "0000000000000000000000000000000000000000000000000000000000000000  shellux-$VERSION-$TARGET.tar.gz" \
    > "$SCRATCH/bad/shellux-$VERSION-$TARGET.tar.gz.sha256"
check "tampered checksum is refused" \
    "! install_pkg shellux $SCRATCH/bad-prefix $SCRATCH/bad > $SCRATCH/bad.log 2>&1 && grep -q 'checksum mismatch' $SCRATCH/bad.log && [ ! -e $SCRATCH/bad-prefix/bin/shellux ]"
check "unsupported platform is refused" \
    "! INSTALL_OS=FreeBSD INSTALL_ARCH=x86_64 install_pkg shellux $SCRATCH/x $DIST > $SCRATCH/os.log 2>&1 && grep -q 'no prebuilt binary for FreeBSD/x86_64' $SCRATCH/os.log"
check "unknown package is refused" \
    "! install_pkg epsh $SCRATCH/y $DIST > $SCRATCH/pkg.log 2>&1 && grep -q 'PACKAGE must be shellux or nulix' $SCRATCH/pkg.log"

# Refusals and variants found in verification.
cp -R "$DIST" "$SCRATCH/nosum"
rm "$SCRATCH/nosum/shellux-$VERSION-$TARGET.tar.gz.sha256"
check "missing checksum file is refused" \
    "! install_pkg shellux $SCRATCH/nosum-prefix $SCRATCH/nosum > $SCRATCH/nosum.log 2>&1 && [ ! -e $SCRATCH/nosum-prefix/bin/shellux ]"
check "a leading v in VERSION is accepted" \
    "PACKAGE=shellux VERSION=v$VERSION PREFIX=$SCRATCH/vprefix BASE_URL=file://$DIST sh $ROOT/install.sh > /dev/null 2>&1 && [ -x $SCRATCH/vprefix/bin/shellux ]"
if [ "$TARGET" = x86_64-unknown-linux-gnu ]; then
    check "the amd64 alias maps to x86_64 Linux" \
        "INSTALL_ARCH=amd64 install_pkg shellux $SCRATCH/amd64 $DIST > /dev/null 2>&1 && [ -x $SCRATCH/amd64/bin/shellux ]"
fi
check "a PREFIX with a space installs" \
    "PACKAGE=shellux VERSION=$VERSION PREFIX='$SCRATCH/pre fix' BASE_URL=file://$DIST sh $ROOT/install.sh > /dev/null 2>&1 && [ -x '$SCRATCH/pre fix/bin/shellux' ]"
mkdir -p "$SCRATCH/nosha/bin"
for tool in sh curl tar gzip cut cp chmod mv mkdir mktemp rm basename uname shasum perl dirname sed grep cat; do
    p=$(command -v "$tool" 2>/dev/null) && ln -sf "$p" "$SCRATCH/nosha/bin/$tool"
done
if [ -e "$SCRATCH/nosha/bin/shasum" ]; then
    check "shasum is used without sha256sum" \
        "PATH=$SCRATCH/nosha/bin PACKAGE=shellux VERSION=$VERSION PREFIX=$SCRATCH/shasum HOME=$SCRATCH BASE_URL=file://$DIST sh $ROOT/install.sh > /dev/null 2>&1 && [ -x $SCRATCH/shasum/bin/shellux ]"
fi
check "package.sh accepts a relative OUT" \
    "(cd $SCRATCH && OUT=reldist VERSION=$VERSION SKIP_BUILD=1 sh $ROOT/scripts/package.sh > /dev/null && [ -f reldist/shellux-$VERSION-$TARGET.tar.gz.sha256 ])"

# Rendered packaging: no placeholders, real checksums, and each PKGBUILD's
# package() installs the expected files from the real tarball.
RENDER=$SCRATCH/render
mkdir -p "$SCRATCH/dist-both"
cp "$DIST"/*.sha256 "$SCRATCH/dist-both/"
for pkg in shellux nulix; do # the other target's sums are stand-ins for the host's
    for target in x86_64-unknown-linux-gnu aarch64-apple-darwin; do
        [ -f "$SCRATCH/dist-both/$pkg-$VERSION-$target.tar.gz.sha256" ] ||
            cp "$DIST/$pkg-$VERSION-$TARGET.tar.gz.sha256" "$SCRATCH/dist-both/$pkg-$VERSION-$target.tar.gz.sha256"
    done
done
LINUX_SUM=$(cut -d ' ' -f 1 "$SCRATCH/dist-both/shellux-$VERSION-x86_64-unknown-linux-gnu.tar.gz.sha256")
check "render packaging" "sh $ROOT/scripts/render-packaging.sh $VERSION $SCRATCH/dist-both $RENDER > /dev/null"
check "no placeholders left" "! grep -rq '@[A-Z_0-9]*@' $RENDER"
check "formula carries the Linux checksum" \
    "grep -q $LINUX_SUM $RENDER/homebrew/shellux.rb"
check "nulix formula depends on shellux" "grep -q 'depends_on \"shellux\"' $RENDER/homebrew/nulix.rb"
check "SRCINFO lists version and checksum" \
    "grep -q \"pkgver = $VERSION\" $RENDER/aur/shellux-bin/.SRCINFO && grep -q \"sha256sums_x86_64 = $LINUX_SUM\" $RENDER/aur/shellux-bin/.SRCINFO"
# Linux-only releases (no macOS builds yet): AUR is rendered, Homebrew is skipped.
mkdir -p "$SCRATCH/dist-linux" "$SCRATCH/dist-darwin"
cp "$SCRATCH"/dist-both/*x86_64-unknown-linux-gnu.tar.gz.sha256 "$SCRATCH/dist-linux/"
cp "$SCRATCH"/dist-both/*aarch64-apple-darwin.tar.gz.sha256 "$SCRATCH/dist-darwin/"
check "Linux-only render writes AUR and skips Homebrew" \
    "sh $ROOT/scripts/render-packaging.sh $VERSION $SCRATCH/dist-linux $SCRATCH/render-linux > $SCRATCH/render-linux.log 2>&1 && [ -f $SCRATCH/render-linux/aur/nulix-bin/.SRCINFO ] && [ ! -e $SCRATCH/render-linux/homebrew ] && grep -q 'skipping Homebrew' $SCRATCH/render-linux.log"
check "missing Linux checksum is refused" \
    "! sh $ROOT/scripts/render-packaging.sh $VERSION $SCRATCH/dist-darwin $SCRATCH/render-bad > $SCRATCH/render.log 2>&1 && grep -q 'missing' $SCRATCH/render.log"
mkdir -p "$SCRATCH/empty-release"
check "macOS without published builds explains it" \
    "! INSTALL_OS=Darwin INSTALL_ARCH=arm64 install_pkg shellux $SCRATCH/mac $SCRATCH/empty-release > $SCRATCH/mac.log 2>&1 && grep -q 'macOS builds are not published' $SCRATCH/mac.log"
if [ "$TARGET" = x86_64-unknown-linux-gnu ]; then
    for pkg in shellux nulix; do
        src=$SCRATCH/aur-src-$pkg
        mkdir -p "$src" "$SCRATCH/aur-pkg-$pkg"
        tar -C "$src" -xzf "$DIST/$pkg-$VERSION-$TARGET.tar.gz"
        check "PKGBUILD package() for $pkg-bin" \
            "(cd $src && pkgdir=$SCRATCH/aur-pkg-$pkg bash -c 'set -e; source \"\$1\"; package' bash $RENDER/aur/$pkg-bin/PKGBUILD)"
    done
    check "shellux-bin installs its files" \
        "[ -x $SCRATCH/aur-pkg-shellux/usr/bin/shellux ] && [ -x $SCRATCH/aur-pkg-shellux/usr/bin/epsh ] && [ -f $SCRATCH/aur-pkg-shellux/usr/share/licenses/shellux-bin/LICENSE-epsh ]"
    check "nulix-bin installs its files" \
        "[ -x $SCRATCH/aur-pkg-nulix/usr/bin/nulix ] && [ -x $SCRATCH/aur-pkg-nulix/usr/bin/nulixctl ] && [ -f $SCRATCH/aur-pkg-nulix/usr/share/doc/nulix/nulix.conf.example ] && grep -qx 'Exec=nulix' $SCRATCH/aur-pkg-nulix/usr/share/applications/nulix.desktop && [ -f $SCRATCH/aur-pkg-nulix/usr/share/icons/hicolor/scalable/apps/nulix.svg ]"
fi

if [ "$failures" -ne 0 ]; then
    echo "$failures check(s) failed"
    exit 1
fi
echo "all install checks passed"
