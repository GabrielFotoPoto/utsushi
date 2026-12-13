# Image Rust nightly epinglee par digest SHA256 (rustlang/rust:nightly-bookworm-slim).
FROM rustlang/rust@sha256:85819b874c510ee39ca0609f22f1d935a234f759840560425663dfbe9c52b096

# Compilateur C++ requis par libfuzzer-sys pour compiler le runtime libFuzzer.
RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential \
    && rm -rf /var/lib/apt/lists/*

# Outil cargo-fuzz (licence MIT OR Apache-2.0) installe globalement en version epinglee.
RUN cargo install --locked cargo-fuzz --version 0.13.2 --root /usr/local \
    && rm -rf "${CARGO_HOME:-/usr/local/cargo}/registry" "${CARGO_HOME:-/usr/local/cargo}/git"

# Utilisateur non root dedie a l'execution du fuzzer.
RUN groupadd --gid 10001 fuzzer \
    && useradd --uid 10001 --gid 10001 --create-home --shell /usr/sbin/nologin fuzzer \
    && mkdir -p /work /out \
    && chown -R fuzzer:fuzzer /work /out

WORKDIR /work

COPY --chown=fuzzer:fuzzer Cargo.toml Cargo.lock ./
COPY --chown=fuzzer:fuzzer crates ./crates
COPY --chown=fuzzer:fuzzer fuzz ./fuzz

RUN sed -i 's/\r$//' /work/fuzz/run.sh && chmod 0755 /work/fuzz/run.sh

USER fuzzer
ENV CARGO_HOME=/home/fuzzer/.cargo

# Pre-construction des 4 cibles dans l'image : l'execution peut tourner sans reseau (--network=none).
RUN cargo fuzz build --fuzz-dir /work/fuzz

ENTRYPOINT ["/work/fuzz/run.sh"]
CMD ["60"]
