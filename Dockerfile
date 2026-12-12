# Build a static musl binary, then ship it alone in an empty image.
FROM rust:1.100.0-alpine@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33 AS build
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
