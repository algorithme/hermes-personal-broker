# Build a static musl binary, then ship it alone in an empty image.
FROM rust:1.100.1-alpine@sha256:b8769b1979dc43609b76fbdedeef1cf9eab05958d18dea18cf8a73e6f50a4ba8 AS build
# A C compiler for aws-lc-sys (rustls's crypto provider); no cmake needed on musl.
RUN apk add --no-cache build-base
WORKDIR /src
# rust-toolchain.toml is left out on purpose: the image already ships the same Rust release
# (Renovate bumps both in its "rust toolchain" group), and copying it would make rustup fetch
# rustfmt and clippy for nothing.
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked && cp target/release/hermes-personal-broker /broker

FROM scratch
COPY --from=build /broker /broker
# Non-root, no shell, no files written at run time: works with a read-only root filesystem.
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/broker"]
