# Prebuilt aarch64 appliance for the spike on `spike/vz-linux-relay`

A transport branch, not for merging: delete it when the spike is done.

`appliance-aarch64.tar.gz` holds `vmlinuz` (a plain arm64 `Image`) and
`initramfs`, built by the unmodified `cargo xtask appliance build` from
commit b43e09a of `spike/vz-linux-relay`, on Linux x86_64 with the xtask
binary compiled for aarch64-unknown-linux-musl and run under qemu-user, so
that it builds the aarch64 appliance. The appliance build runs on Linux
only, so it cannot be built on the Mac the spike runs on.

    7c3f53f69a82a471f3d84284fdd1af2da9c0b14507b92b54db90430da0b672b3  vmlinuz
    d8e0933d99875ac9c1ebb10c8236ab479d8ce2e40fd44c7d3fc7629c4029d9d7  initramfs
    343260fbb2bae79a1641dfc9230bfc2d12d805ca55e92f1ac2816d977702dd14  appliance-aarch64.tar.gz
