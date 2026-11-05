# Build: docker build -t keelson .
FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY migrations migrations
COPY web web
COPY tests tests
ARG CARGO_BUILD_JOBS=2
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}
RUN cargo build --release --locked --bin keelson

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /src/target/release/keelson /usr/local/bin/keelson
ENV BIND=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/keelson"]
CMD ["serve"]
