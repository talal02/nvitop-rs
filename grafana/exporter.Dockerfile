FROM rust:slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim
COPY --from=build /src/target/release/nvitop-rs /usr/local/bin/nvitop-rs
ENTRYPOINT ["nvitop-rs", "exporter"]
