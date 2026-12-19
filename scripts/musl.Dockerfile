FROM python:3.13-alpine3.24@sha256:d76f585fb0d5107dd47143da5e61554fd9cae656a30f3470f815cb8475769b6a

RUN apk add --no-cache bash binutils gcc g++ git musl-dev
RUN echo 'uv==0.9.24 --hash=sha256:488a07e59fb417bf86de5630197223b7a0223229e626afc124c26827db78cff8' > /tmp/uv.txt \
    && python -m pip install --no-deps --only-binary=:all: --require-hashes -r /tmp/uv.txt
ADD --checksum=sha256:1552169aba2836777136ccff7a381e95c17233b5d8250cd5e10ae3cb971bfcfc --chmod=0755 \
    https://static.rust-lang.org/rustup/archive/1.29.3/x86_64-unknown-linux-musl/rustup-init /usr/local/bin/rustup-init

ARG BUILDER_UID
ARG BUILDER_GID
RUN addgroup -g "$BUILDER_GID" builder && adduser -D -u "$BUILDER_UID" -G builder -h /builder builder
USER builder
ENV HOME=/builder PATH=/builder/.cargo/bin:$PATH
RUN rustup-init -y --no-modify-path --default-host x86_64-unknown-linux-musl --default-toolchain none
