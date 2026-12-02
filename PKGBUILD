# Maintainer: zerosign
pkgname=smux-git
pkgver=0.1.0.r106.gf74c4df
pkgrel=1
pkgdesc="High-performance single-threaded terminal multiplexer written in Rust with std::simd and rustix"
arch=('x86_64')
url="https://github.com/zerosign/smux"
license=('MIT' 'Apache-2.0')
depends=('gcc-libs' 'glibc')
makedepends=('rustup' 'git')
provides=('smux')
conflicts=('smux')
source=()
sha256sums=()
options=('!lto')

pkgver() {
  cd "$startdir"
  local base_ver
  base_ver=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
  printf "%s.r%s.g%s" \
    "${base_ver:-0.1.0}" \
    "$(git rev-list --count HEAD)" \
    "$(git rev-parse --short HEAD)"
}

build() {
  export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-nightly}"
  export CARGO_TARGET_DIR="$startdir/target"
  export RUSTFLAGS="${RUSTFLAGS:--C target-cpu=native}"
  cargo build --release --locked \
    --target "${CARCH}-unknown-linux-gnu" \
    -Z build-std=core,alloc,std,panic_abort \
    --config 'profile.release.lto="fat"' \
    --manifest-path "$startdir/Cargo.toml"
}

check() {
  export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-nightly}"
  export CARGO_TARGET_DIR="$startdir/target"
  cargo test --locked --manifest-path "$startdir/Cargo.toml"
}

package() {
  install -Dm755 "$startdir/target/${CARCH}-unknown-linux-gnu/release/smux" "$pkgdir/usr/bin/smux"
}
