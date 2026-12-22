# Image Rust nightly epinglee par digest SHA256 (rustlang/rust:nightly-bookworm-slim).
FROM rustlang/rust@sha256:85819b874c510ee39ca0609f22f1d935a234f759840560425663dfbe9c52b096

# Compilateur C++ requis par libfuzzer-sys pour compiler le runtime libFuzzer.
RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential \
    && rm -rf /var/lib/apt/lists/*

# Outil cargo-fuzz (licence MIT OR Apache-2.0) installe globalement en version epinglee.
RUN cargo install cargo-fuzz --version 0.13.2 --locked --root /usr/local \
    && rm -rf "${CARGO_HOME:-/usr/local/cargo}/registry" "${CARGO_HOME:-/usr/local/cargo}/git"

# Utilisateur non root dedie a l'execution du fuzzer.
RUN groupadd --gid 10001 fuzzer \
    && useradd --uid 10001 --gid 10001 --create-home --shell /usr/sbin/nologin fuzzer \
    && mkdir -p /work /out \
    && chown -R fuzzer:fuzzer /work /out

WORKDIR /work

COPY --chown=fuzzer:fuzzer Cargo.toml Cargo.lock ./
COPY --chown=fuzzer:fuzzer crates/utsushi-fuzz/Cargo.toml ./crates/utsushi-fuzz/
COPY --chown=fuzzer:fuzzer crates/utsushi-fuzz/src ./crates/utsushi-fuzz/src
COPY --chown=fuzzer:fuzzer crates/utsushi-analyze/Cargo.toml ./crates/utsushi-analyze/
COPY --chown=fuzzer:fuzzer crates/utsushi-analyze/src ./crates/utsushi-analyze/src
COPY --chown=fuzzer:fuzzer crates/utsushi-audio/Cargo.toml ./crates/utsushi-audio/
COPY --chown=fuzzer:fuzzer crates/utsushi-audio/src ./crates/utsushi-audio/src
COPY --chown=fuzzer:fuzzer crates/utsushi-ipc/Cargo.toml ./crates/utsushi-ipc/
COPY --chown=fuzzer:fuzzer crates/utsushi-ipc/src ./crates/utsushi-ipc/src
COPY --chown=fuzzer:fuzzer crates/utsushi-store/Cargo.toml ./crates/utsushi-store/
COPY --chown=fuzzer:fuzzer crates/utsushi-store/src ./crates/utsushi-store/src
COPY --chown=fuzzer:fuzzer crates/utsushi-process/Cargo.toml ./crates/utsushi-process/
COPY --chown=fuzzer:fuzzer crates/utsushi-process/src ./crates/utsushi-process/src
COPY --chown=fuzzer:fuzzer crates/utsushi-process/examples ./crates/utsushi-process/examples
COPY --chown=fuzzer:fuzzer crates/utsushi-media/Cargo.toml ./crates/utsushi-media/
COPY --chown=fuzzer:fuzzer crates/utsushi-media/src ./crates/utsushi-media/src
COPY --chown=fuzzer:fuzzer crates/utsushi-riff/Cargo.toml ./crates/utsushi-riff/
COPY --chown=fuzzer:fuzzer crates/utsushi-riff/src ./crates/utsushi-riff/src
COPY --chown=fuzzer:fuzzer fuzz/Cargo.toml fuzz/Cargo.lock fuzz/run.sh ./fuzz/
COPY --chown=fuzzer:fuzzer fuzz/fuzz_targets ./fuzz/fuzz_targets
COPY --chown=fuzzer:fuzzer fuzz/seeds ./fuzz/seeds

RUN sed -i 's/\r$//' /work/fuzz/run.sh && chmod 0755 /work/fuzz/run.sh

USER fuzzer
ENV CARGO_HOME=/home/fuzzer/.cargo

# Pre-construction des 4 cibles dans l'image (--locked) : l'execution peut tourner sans reseau (--network=none).
RUN cargo fetch --locked --manifest-path /work/fuzz/Cargo.toml \
    && CARGO_NET_OFFLINE=true cargo fuzz build --fuzz-dir /work/fuzz

ENTRYPOINT ["/work/fuzz/run.sh"]
CMD ["60"]
