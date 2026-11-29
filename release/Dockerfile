# The toolchain that every emulator's Linux x86-64 release is built with, by CI and by
# release/build-linux.sh alike. It is xbemu's.
#
# The base is manylinux_2_28 (AlmaLinux 8): what is linked here needs glibc 2.28 at most, which
# every current distribution has.
FROM quay.io/pypa/manylinux_2_28_x86_64:latest

# The libraries that forge-app links, and what makes the AppImage.
RUN dnf install -y --setopt=install_weak_deps=False \
        clang lld git alsa-lib-devel systemd-devel squashfs-tools file \
    && dnf clean all

ARG RUST_TOOLCHAIN
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
      | sh -s -- -y --no-modify-path --profile minimal \
            --default-toolchain "${RUST_TOOLCHAIN:?}" --component rustfmt,clippy \
    && chmod -R a+rwX /opt/rustup /opt/cargo

# AppImage's static type 2 runtime, the head of every AppImage built here.
ARG APPIMAGE_RUNTIME=20251108
RUN curl -fsSL -o /opt/appimage-runtime-x86_64 \
      "https://github.com/AppImage/type2-runtime/releases/download/${APPIMAGE_RUNTIME}/runtime-x86_64" \
    && chmod 644 /opt/appimage-runtime-x86_64

WORKDIR /src
