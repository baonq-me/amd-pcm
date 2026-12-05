# scripts

| Path | Purpose |
|------|---------|
| `systemd/amd-pcm-sensor-server.service` | systemd unit (runs with CAP_PERFMON + CAP_DAC_READ_SEARCH, no root) |
| `pm2/amd-pcm-sensor-server.pm2.json` | pm2 app definition for the sensor server |
| `pm2/amd-pcm-memory-exporter.pm2.json` | pm2 app definition for `amd-pcm-memory -serve` |
| `caddy/Caddyfile.sensor-server` | Caddy HTTPS reverse proxy (basic auth) in front of the sensor server |
| `caddy/Caddyfile.memory-exporter` | Same for the `amd-pcm-memory -serve` exporter |
| `grafana/amd-pcm-dashboard.json` | Grafana dashboard (also served live at `/dashboard`) |
| `grafana/prometheus.yml`, `grafana/docker-compose.yml` | Prometheus + Grafana stack |
| `validation/iio_validate.py` | accuracy validation for `amd-pcm-iio` (GPU H2D/D2H/bidirectional, NIC download/upload, DF view of DMA) |
| `tools/ansi2svg.py` | renders a captured terminal session (ANSI colour) as the terminal-window SVGs used in the README |
| `tools/check_docs.py` | checks `docs/` file names, document headers, asset names and links (runs in CI) |

`validation/iio_validate.py` must run as root. It needs the release binaries
(`cargo build --release`) and the GPU load generator built with
`nvcc -O2 -o target/gpu_copy examples/gpu_copy.cu`:

```
cargo build --release
nvcc -O2 -o target/gpu_copy examples/gpu_copy.cu
sudo scripts/validation/iio_validate.py [--quick] [--out target/iio_validation.json]
```
