# GTT Cloud roadmap

The milestones of this repository, in build order. Each one ends in something that runs. They are named S1, S2, …
([ADR 0058](docs/decisions/0058-each-repository-has-its-own-roadmap.md)). The desktop and the shared crates have their
own roadmaps: [gtt-desktop](https://github.com/GameplayTimeTracker/gtt-desktop/blob/rewrite/ROADMAP.md) (D1, D2, …)
and [gtt-common](https://github.com/GameplayTimeTracker/gtt-common/blob/main/ROADMAP.md) (C1, C2, …).

A milestone that needs work in another repository says so in a **Needs** line. A change to the API lands in
`gtt-common` first and gets a tag, then here, then in the desktop
([ADR 0054](docs/decisions/0054-three-repositories-and-a-published-server-image.md)).

## Before the split

The project-wide milestones M5 and M6 built the server: Postgres, accounts, web sessions, roles and permissions, HTTP
hardening, the image and the example compose file, the web UI's account and admin pages (M5), and then desktop
pairing, game identity, session sync, the search and game lookup of the SGDB proxy, and the games, sessions, stats and
devices pages (M6). The record of each one, with what is not tested, is in [docs/roadmap.md](docs/roadmap.md).

Not tested from those milestones: the server behind a real reverse proxy with TLS (only Caddy with `tls internal` ran
locally), several replicas, Docker's userland proxy with IPv6 clients, HTTP/2 abuse, the SGDB proxy against the real
SGDB, and pairing end to end against the real desktop.

## S1: Save storage

**Needs:** C1 (the wire types of save sync, in a `gtt-common` tag). The desktop side is D1.

- Resumable uploads, `blobs:check`, snapshot commit, retention and trash.
- Quota reservation for open uploads, blob GC with the grace period, and a test that runs a commit and GC at the same
  time.
- The per-device upload and download permissions, stored since M6, are enforced
  ([ADR 0043](docs/decisions/0043-desktop-pairing-oauth-devices-token-rotation-revocation.md)).
- The migration with `blobs`, `save_snapshots`, `save_snapshot_entries`, `upload_sessions`, `admin_save_unlocks` and
  the foreign key `users.profile_picture_blob_id` ([cloud-schema.md](docs/data/cloud-schema.md)).
- Web UI: browse snapshots, download as zip.
- Admin save access behind the confirmation string, with audit logging.

## S2: Social and polish

**Needs:** C2 (the wire types of presence, profiles, rankings and the SGDB asset routes). The desktop side is D2.

- Presence, the SSE feed, public profiles, shared stats for identified games.
- Rankings: per game and overall, weekly and all-time.
- Private session from the web UI. The desktop sets it from the tray in D2.
- Profile pictures: upload, storage and serving, with two-way sync to the desktop.
- SGDB proxy: the asset and image routes with the image cache, and its status for admins. Search and game lookup
  came with M6 ([ADR 0046](docs/decisions/0046-sgdb-proxy-search-and-game-lookup-in-m6.md)).
- Admin catalog merge, quotas and audit log view.
- The rollup with public and all-visibility seconds, which also serves the user's own totals, its consistency test
  and `cloud-server rebuild-totals`
  ([ADR 0055](docs/decisions/0055-own-totals-from-the-rollup-with-a-consistency-test-and-a-rebuild.md)).
- Disabled users hidden from everything public, and account deletion by an admin or the user: disable at once, purge
  after 30 days into an anonymous tombstone ([ADR 0056](docs/decisions/0056-disabled-and-deleted-users.md)).
- A test of the presence relay with two replicas
  ([ADR 0053](docs/decisions/0053-several-replicas-with-limits-per-replica.md)).

## S3: The first public release

- The image release workflow: a `v1.*` tag builds `amd64` and `arm64` on native runners, tests each, and pushes
  `ghcr.io/gameplaytimetracker/gtt-cloud` with the tags `1.2.0`, `1.2`, `1` and `latest`, a keyless cosign
  signature, build provenance and an SBOM
  ([ADR 0054](docs/decisions/0054-three-repositories-and-a-published-server-image.md)).
- The [operator guide](docs/guides/cloud-operator.md) pulls the published image, and shows how to check its signature
  and provenance.

## Backlog

These items are not scheduled. Each one needs its own design round before it is put into a milestone.

- **S3-compatible blob storage** (MinIO, R2) behind the `BlobStore` trait. The local volume is enough for v1.
- **Federation.** Sharing catalog data between servers. The desktop part, connecting one install to several servers,
  is in the desktop's backlog.
