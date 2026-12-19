FROM rust:1.96-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim
COPY --from=build /src/target/release/astro-api /usr/local/bin/astro-api
USER 1000:1000
ENTRYPOINT ["/usr/local/bin/astro-api"]
CMD ["--help"]
