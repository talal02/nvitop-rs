# Grafana dashboard

Prometheus and Grafana with nvitop's dashboard, fed by `nvitop-rs exporter`. Needs Docker and the NVIDIA Container Toolkit.

```bash
cd grafana
docker compose up --build      # then open http://localhost:3000
```

`dashboard.json`, the provisioning files, `Dockerfile` and `docker-compose.yml` come from
[nvitop-exporter](https://github.com/XuehaiPan/nvitop/tree/v1.7.2/nvitop-exporter) (Apache-2.0, see `LICENSE`);
the only change is that the exporter service builds this repository.

Grafana starts with anonymous admin access, as upstream does. Do not expose port 3000 to an untrusted network.
