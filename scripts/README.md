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
