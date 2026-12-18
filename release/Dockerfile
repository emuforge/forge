# The toolchain that every emulator's Linux glibc release (x86_64 and aarch64) is built with, by CI
# and by release/build-linux.sh alike. It is xbemu's.
#
# The base is manylinux_2_28 (AlmaLinux 8): what is linked here needs glibc 2.28 at most, which
# every current distribution has.
#
# Nothing here compiles anything: each step only fetches, so build-linux.sh runs it again when it
# fails, and goes on from the steps that worked.
ARG BASE_ARCH=x86_64
FROM quay.io/pypa/manylinux_2_28_${BASE_ARCH}:latest

# The libraries that forge-app links, what makes the AppImage (gensquashfs, from EPEL, writes zstd,
# which mksquashfs 4.3 here cannot), and what builds a core's C and C++ parts (xbemu's, which the
# front end builds too: cmake, ninja and python3).
RUN dnf install -y --setopt=install_weak_deps=False epel-release \
    && dnf install -y --setopt=install_weak_deps=False \
        clang lld git alsa-lib-devel systemd-devel squashfs-tools squashfs-tools-ng file cmake \
        ninja-build python3 \
    && dnf clean all

ARG RUST_TOOLCHAIN
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
# It is not piped into sh, as a failed download would then look like one that worked.
RUN curl --proto '=https' --tlsv1.2 -sSf -o /tmp/rustup-init.sh https://sh.rustup.rs \
    && sh /tmp/rustup-init.sh -y --no-modify-path --profile minimal \
            --default-toolchain "${RUST_TOOLCHAIN:?}" --component rustfmt,clippy \
    && rm /tmp/rustup-init.sh \
    && chmod -R a+rwX /opt/rustup /opt/cargo

# AppImage's static type 2 runtime, the head of every AppImage built here.
ARG APPIMAGE_RUNTIME=20251108
RUN arch=$(uname -m) \
    && curl -fsSL -o "/opt/appimage-runtime-${arch}" \
      "https://github.com/AppImage/type2-runtime/releases/download/${APPIMAGE_RUNTIME}/runtime-${arch}" \
    && chmod 644 "/opt/appimage-runtime-${arch}"

WORKDIR /src
