# firerow from source: `docker build -t firerow .`
# (Release images are built from the release binaries: .github/Dockerfile.release.)
FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN cargo build --release --locked && mkdir -p /out/data && cp target/release/firerow /out/

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /out/firerow /usr/local/bin/firerow
COPY --from=build --chown=nonroot:nonroot /out/data /data
WORKDIR /data
ENV FIREROW_HOST=0.0.0.0 FIREROW_PORT=8080
EXPOSE 8080
VOLUME /data
ENTRYPOINT ["/usr/local/bin/firerow"]
CMD ["/data/firerow.yaml"]
