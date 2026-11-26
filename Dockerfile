# Build:  docker build -t amd-pcm .
# Run:    docker run -d --privileged -p 9738:9738 amd-pcm
#         (needs access to the host PMUs: --privileged, or --cap-add PERFMON plus
#          a host perf_event_paranoid <= 2; mount /sys read-only for topology)
FROM rust:1.93-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked

FROM debian:bookworm-slim
COPY --from=build /src/target/release/amd-pcm-memory /usr/bin/
COPY --from=build /src/target/release/amd-pcm-sensor-server /usr/bin/
EXPOSE 9738
ENTRYPOINT ["/usr/bin/amd-pcm-sensor-server"]
CMD ["--port", "9738"]
