# GTT Cloud

The optional, self-hosted server of [Gameplay Time Tracker](https://github.com/GameplayTimeTracker/gtt-desktop),
shipped as one Docker image: a Rust server (axum, Postgres 17) with its Vue 3 web UI embedded.

- sync of sessions and save backups between your PCs
- a web UI with user roles
- "now playing" for friends on the same server, with private sessions
- a shared SteamGridDB proxy, so users do not need their own API key

> **Not released yet.** The server is built in milestones. The project publishes no image yet: you build it from
> `docker/Dockerfile`.

- Run it: the [operator guide](docs/guides/cloud-operator.md).
- The plan: [ROADMAP.md](ROADMAP.md).
- The design: [docs/architecture/cloud.md](docs/architecture/cloud.md). The docs and the Claude skills are the same
  in all three repositories ([ADR 0057](docs/decisions/0057-the-split-now-with-shared-docs-and-skills-in-every-repository.md)).

## Repositories

| Repository | Contents |
|---|---|
| [gtt-desktop](https://github.com/GameplayTimeTracker/gtt-desktop) | GTT Desktop, and `@gtt/ui`, which this web UI uses |
| **gtt-server** (this one) | `crates/cloud-server`, `apps/cloud-web`, `docker/` |
| [gtt-common](https://github.com/GameplayTimeTracker/gtt-common) | `protocol` and `sgdb`, pinned by tag in `Cargo.toml` |

## Development

```sh
pnpm install
pnpm --filter @gtt/cloud-web build      # cloud-server embeds apps/cloud-web/dist
docker compose -f docker/compose.test.yml up -d
DATABASE_URL=postgres://gtt_test:gtt_test@127.0.0.1:55432/gtt_test cargo test --workspace
```

## License

GNU General Public License v3.0. See [LICENSE](LICENSE).
