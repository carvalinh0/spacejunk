# Benchmarks spacejunk as it is in this checkout against the latest GitHub
# release and other tools, on generated files. From the repository root:
#
#   docker build -f bench/Dockerfile -t spacejunk-bench .
#   docker run --rm --tmpfs /tmp:size=4g spacejunk-bench
#
# Options after the image name go to bench/run.py (--help lists them).
# `--build-arg BASE_REF=v1.4.0` compares with that tag instead of the latest.

FROM rust:1-trixie AS rust
ARG BASE_REF=latest
RUN cargo install --locked --root /out dua-cli@3.2.0 \
    && cargo install --locked --root /out du-dust@1.2.8 \
    && cargo install --locked --root /out diskus@0.9.0

# Changes with every release, so a cached image does not keep an old one.
ADD https://api.github.com/repos/carvalinh0/spacejunk/releases/latest /latest.json
RUN ref="$BASE_REF"; \
    if [ "$ref" = latest ]; then \
        ref=$(python3 -c 'import json; print(json.load(open("/latest.json"))["tag_name"])'); \
    fi; \
    git clone --depth 1 --branch "$ref" https://github.com/carvalinh0/spacejunk.git /release \
    && cargo build --release --locked --manifest-path /release/Cargo.toml \
    && install /release/target/release/spacejunk /out/bin/spacejunk-release \
    && echo "$ref" > /out/release-ref

COPY Cargo.toml Cargo.lock /current/
COPY src /current/src
# Built like the release, with the same toolchain: only the source differs.
RUN cargo build --release --locked --manifest-path /current/Cargo.toml \
    && install /current/target/release/spacejunk /out/bin/spacejunk

FROM debian:trixie-slim
ARG TARGETARCH
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl python3 time tmux \
    && rm -rf /var/lib/apt/lists/*
RUN set -e; \
    case "$TARGETARCH" in \
        arm64) ncdu=aarch64 gdu=arm64 \
            ncdu_sum=5bf4a37e8b5e1ecc6863475dc800c6a0d73b9cd1452e37d744edd3df0b58dac0 \
            gdu_sum=27c15cf3a7c6d85076e948f02db914501302a91f41e57ea54a7627479900d217 ;; \
        *) ncdu=x86_64 gdu=amd64 \
            ncdu_sum=0c6c84b3f763c33baa051c8327f0e736f46f33a8cc061bb951d24517a8c5d73e \
            gdu_sum=a65ac69f50eba435e3a095e1e83a6749e1c90674773c471887050bee9ea21e66 ;; \
    esac; \
    cd /tmp; \
    curl -fsSLo ncdu.tgz "https://dev.yorhel.nl/download/ncdu-2.9.1-linux-$ncdu.tar.gz"; \
    curl -fsSLo gdu.tgz "https://github.com/dundee/gdu/releases/download/v6.0.0/gdu_linux_$gdu.tgz"; \
    printf '%s  ncdu.tgz\n%s  gdu.tgz\n' "$ncdu_sum" "$gdu_sum" | sha256sum -c -; \
    tar xzf ncdu.tgz -C /usr/local/bin; \
    tar xzf gdu.tgz -C /usr/local/bin; \
    mv "/usr/local/bin/gdu_linux_$gdu" /usr/local/bin/gdu; \
    rm ncdu.tgz gdu.tgz
COPY --from=rust /out/bin/ /usr/local/bin/
COPY --from=rust /out/release-ref /release-ref
COPY bench/run.py /bench/run.py
ENV LANG=C.UTF-8
ENTRYPOINT ["python3", "/bench/run.py"]
