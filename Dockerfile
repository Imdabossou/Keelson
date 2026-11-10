# Build: docker build -t keelson .
FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY migrations migrations
COPY web web
COPY docs/help docs/help
COPY tests tests
ARG CARGO_BUILD_JOBS=2
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}
RUN cargo build --release --locked --bin keelson

# Debian slim rather than distroless, for the OCR the bill reader uses. Still runs as an unprivileged user.
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates tesseract-ocr tesseract-ocr-eng poppler-utils \
 && rm -rf /var/lib/apt/lists/* && useradd --uid 65532 --no-create-home --shell /usr/sbin/nologin nonroot \
 && mkdir /models && chown 65532:65532 /models
USER 65532:65532
COPY --from=build /src/target/release/keelson /usr/local/bin/keelson
ENV BIND=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/keelson"]
CMD ["serve"]
