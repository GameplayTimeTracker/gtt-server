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

**Done.** The save sync types come from `gtt-common` `v0.2.2` (shared path rules, ADR 0067), and `server-info` says `save_storage: true`
([ADR 0059](docs/decisions/0059-save-sync-wire-types-their-release-and-the-save-storage-flag.md)). Every save route
with its auth, CSRF group, body limit and error codes, upload chunks of 4 MiB within the request timeouts, and a stall
timeout for downloads ([ADR 0060](docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md)).
Migration `0003` with the save tables and the 10 GiB quota for existing users, the blob store on a data volume that
every replica shares, resumable tus-style uploads with the hash state in Postgres, chunks read before the row lock, the
last chunk completing the upload, and quota reservations under a user lock
([ADR 0061](docs/decisions/0061-uploads-the-blob-store-and-quotas.md)). The snapshot commit with the shared path rules,
retention into the trash with kept snapshots, trash restore and purge, blob GC with the 24-hour grace period that a
`blobs:check` refreshes, the orphan sweep, jobs that one replica runs at a time, and a test that races a commit against
GC in both orders ([ADR 0062](docs/decisions/0062-snapshots-retention-trash-and-blob-gc.md)). Blob downloads with a
single range and archives streamed by a stored-zip writer of our own with Zip64, because `async_zip` writes Zip64
descriptors that `unzip` refuses, with headers that never render a save
([ADR 0063](docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md)). Quotas and storage per user for
admins, moved from S2, and admin save access behind the typed confirmation, with an unlock per admin and an audit row
for each unlock and download ([ADR 0064](docs/decisions/0064-admin-storage-quotas-and-save-access.md)). The web UI's
saves, trash, retention, admin storage and admin save access pages
([ADR 0065](docs/decisions/0065-the-s1-web-ui-saves-trash-retention-and-admin-storage.md)). The per-device upload and
download permissions are enforced, and one table-driven test checks every save route for each kind of caller. A
security review of the whole milestone closed its gaps
([ADR 0066](docs/decisions/0066-s1-security-review-decisions.md)): the manifest check runs in linear memory, behind
commit slots; snapshot entries count against the quota; a failed commit never deletes a file that a row may name; a
dropped request cannot cut a chunk write in half; blob downloads have slots per user; the free-space check counts every
open upload; and paths whose look-alike characters map to a traversal are refused. Not tested: several replicas
sharing one data volume (the jobs' locks and the hash state in Postgres are built for it, but no test runs two server
processes), a real reverse proxy in front of large uploads and downloads (buffering, its own timeouts), uploads and
downloads of several GiB over a real network (the zip writer was checked by hand with a 4.5 GB entry), a slow line
below about 1.1 Mbit/s with smaller chunks, a full data volume in the middle of a write, the archives in Windows
extractors, and the desktop side of the protocol, which comes with D1.

## S2: The social core

**Needs:** C2 (the wire types of presence, privacy, profiles and rankings). The desktop side is D2. S2 is the first
half of M8; S3 is the second ([ADR 0070](docs/decisions/0070-s2-splits-into-social-core-and-pictures-sgdb-images-and-admin-tools.md)).

- Presence, the SSE feed, public profiles, shared stats for identified games.
- Rankings: per game and overall, weekly and all-time.
- Private session from the web UI. The desktop sets it from the tray in D2.
- The rollup with public and all-visibility seconds, which also serves the user's own totals, its consistency test
  and `cloud-server rebuild-totals`
  ([ADR 0055](docs/decisions/0055-own-totals-from-the-rollup-with-a-consistency-test-and-a-rebuild.md)).
- Disabled users hidden from everything public, and account deletion by an admin or the user: disable at once, purge
  after 30 days into an anonymous tombstone ([ADR 0056](docs/decisions/0056-disabled-and-deleted-users.md)).
- A test of the presence relay with two replicas
  ([ADR 0053](docs/decisions/0053-several-replicas-with-limits-per-replica.md)).

**Done.** The migration `0004`, the rollup `user_game_daily_totals` and `cloud-server rebuild-totals`, which also serves
the user's own totals ([ADR 0074](docs/decisions/0074-migration-0004-and-the-rollup.md),
[ADR 0055](docs/decisions/0055-own-totals-from-the-rollup-with-a-consistency-test-and-a-rebuild.md)). Privacy
settings, the private session and the private-mode periods, with the effective visibility of every synced session
([ADR 0073](docs/decisions/0073-effective-visibility-the-private-session-and-private-mode-periods.md)). Presence: the
desktop's `PUT` and `DELETE`, the "now playing" feed over SSE, the relay between replicas with `LISTEN` and `NOTIFY`,
and the stale job ([ADR 0075](docs/decisions/0075-presence-the-sse-feed-and-the-relay-between-replicas.md)). Public
profiles, the shared stats of a verified game and the weekly and all-time rankings, which read only the public seconds
of the rollup ([ADR 0076](docs/decisions/0076-public-profiles-shared-game-stats-and-rankings.md)). Disabled users hidden
from everything public, and account deletion by an admin or the user, with the purge into a tombstone after
`GTT_TRASH_RETENTION_DAYS` ([ADR 0077](docs/decisions/0077-disabling-and-deleting-users-as-built.md)). `social` in
`server-info`, and the routes on the wire types of C2
([ADR 0072](docs/decisions/0072-c2-social-wire-types-their-release-and-the-s2-routes.md)). The privacy, now playing,
profile, rankings and delete-account pages of the web UI, with one presence stream per browser
([ADR 0078](docs/decisions/0078-the-s2-web-ui.md)). The owner decisions are in
[ADR 0071](docs/decisions/0071-s2-owner-decisions-deleted-user-game-saves-unverified-games-and-the-rolling-week.md).
A security review of the whole milestone found no way to read another user's private data, and closed its gaps
([ADR 0079](docs/decisions/0079-s2-security-review-and-implementation-details.md)): a live session stays private after
its row goes stale, a stream slot lives in the task that writes the stream (the S1 download slots too), users who are
private at the upgrade get a period, a deletion cannot be cancelled once the purge is due, and presence writes are
limited per device. The same ADR records the lock order and the other implementation details. Not tested: several real
replicas as separate processes behind a real proxy (the relay test runs two server states in one process on one
database), SSE through a real reverse proxy (buffering, timeouts, HTTP/2), browsers other than the one the tests use
(jsdom only; the Web Locks and `localStorage` lease paths are unit-tested with mocks), presence from a real desktop
(D2), very large histories in the rollup and `rebuild-totals` on a large database, the purge of a user with very many
files, and the ranking cache under many verified games.

## S3: Profile pictures, SGDB images and admin tools

**Needs:** S2 and C3 (the wire types of profile pictures, the SGDB asset routes, the catalog merge and the audit log).
The desktop side is D2 ([ADR 0070](docs/decisions/0070-s2-splits-into-social-core-and-pictures-sgdb-images-and-admin-tools.md)).

- Profile pictures: upload, storage and serving, with two-way sync to the desktop.
- SGDB proxy: the asset and image routes with the image cache, and its status for admins. Search and game lookup
  came with M6 ([ADR 0046](docs/decisions/0046-sgdb-proxy-search-and-game-lookup-in-m6.md)).
- Admin catalog merge, which also rewrites the rollup of the merged games.
- The audit log view. The admin quota pages were built in S1
  ([ADR 0064](docs/decisions/0064-admin-storage-quotas-and-save-access.md)).

**Done.** The owner decisions are in
[ADR 0081](docs/decisions/0081-s3-owner-decisions-the-fold-sgdb-images-profile-pictures-avatars-and-the-audit-log-view.md),
and the routes on the wire types of C3, with `pictures` in `server-info`, in
[ADR 0082](docs/decisions/0082-c3-wire-types-their-release-and-the-s3-routes.md). Migration `0005` with the picture,
SGDB image and audit tables, and pictures taken out of the blob store, the purge's blob step and blob GC. Profile
pictures: JPEG, PNG, WebP and SVG in, with a crop, converted to lossy WebP at 512, 256, 128 and 64 pixels in their own
folder of the data volume, a history of 5 with pick, removal and delete, served to the owner and to every logged-in
user while current, deleted by the purge and swept when orphaned
([ADR 0083](docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md)). The SGDB asset and image
routes, with the asset lists in the Postgres cache, the images on the data volume under a size cap with LRU eviction,
and the admin's SGDB status
([ADR 0084](docs/decisions/0084-sgdb-asset-and-image-routes-the-image-cache-and-the-admin-status.md)). The admin catalog
merge with the fold of a user's two user games, the one-step redirect, the rollup recompute and its place in the
consistency test ([ADR 0085](docs/decisions/0085-the-catalog-merge-and-the-fold.md)). The audit log view with its
filters and a CSV export safe against formula injection
([ADR 0086](docs/decisions/0086-the-audit-log-view-and-its-csv-export.md)). The web UI's picture section with its crop
step, avatars in place of the initials, SGDB icons and heroes, and the SGDB, catalog and audit log pages
([ADR 0087](docs/decisions/0087-the-s3-web-ui.md)). A security review of the whole milestone closed its gaps
([ADR 0088](docs/decisions/0088-s3-security-review-and-implementation-details.md)): every picture conversion runs in a
worker process with 10 s of CPU and 1 GiB of memory and is killed at its deadline, SVG copies of `<use>` count against
the element limit, a raster conversion makes fewer copies, SGDB hits are streamed, a fold ends the admin unlocks of
both user games, an `/api/` answer is cacheable only when its handler marks it, each upstream SGDB call costs one unit
of the user's limit, and the CSP allows `blob:` images so that the crop step works in a browser. The same ADR records
the lock order of the merge and the other implementation details. Not tested: the real SGDB API and CDN (a fake stands
in for them), very large image caches and eviction under load, several replicas sharing the image cache and the
picture folder (the locks and rows are built for it, but no test runs two server processes), image and SVG inputs
beyond the test corpus (no fuzzing; animated PNG and WebP inputs, because the test encoder cannot write them), the
8192-pixel JPEG conversion in a debug build (it needs `--release`), memory use with both conversion slots full on a
small host, the CSV in real spreadsheet apps, the crop step, lazy loading and the layout in a real browser (jsdom
only), a data volume where `tmp/` and `avatars/` are on different file systems, and the desktop's side of the picture
sync, which comes with D2.

## S4: A visual redesign of the web UI

**Needs:** D3 (the redesigned tokens, built-in themes, component classes and icons in `@gtt/ui`, and the screenshot
tooling). The decisions are [ADR 0092](docs/decisions/0092-a-visual-redesign-before-the-first-releases-d3-and-s4.md),
and the agreed list is [ADR 0093](docs/decisions/0093-the-redesign-list-from-the-audit-and-the-features-split-into-d4.md).

**Done.** Every page of the web UI is on the shared parts of D3, in Dark and Light. The tests open every page in both
themes and at a phone's width (`apps/cloud-web/e2e`), and `scripts/screenshots.sh` compares the pictures locally. The
stats chart draws in the width of its panel, so its text keeps its size on a phone, and its colours stay apart in both
themes. Not tested: a real phone or tablet (Chromium's emulation only), Firefox and Safari, a screen reader on the new
header and side bar, and the pages against a real server with real SGDB images.

- The web UI pins the `@gtt/ui` commit of D3 and moves every page onto it. What changes is ADR 0093 § 4: the header
  with a logo mark, icon nav buttons that hide on scroll down, a side bar at phone widths, icon buttons and modals for
  saves, trash, pictures and admin actions, and the layout findings of the audit.
- Look and layout only: the type, spacing, components and icons, and the layout and navigation of the web UI's pages.
  No new feature and no new flow.
- The same built-in Dark and Light themes as the desktop. The web UI follows the browser's `prefers-color-scheme`
  instead of its one fixed theme.
- Playwright screenshot tests of every page of the web UI in Dark and Light. No picture is committed: CI opens every
  page, and only a local run compares pictures (ADR 0094).

## S5: The shared charts in the web UI

**Needs:** the shared chart of D4 in `@gtt/ui`, and C4 (stats over long ranges, in a `gtt-common` tag). The decisions are
[ADR 0096](docs/decisions/0096-theme-sync-and-the-web-theme-editor-are-d5-and-the-releases-come-last.md) § 2.

- The Stats page moves from its own chart to the shared one: custom ranges, bar or line charts, bars split per game with
  a legend, and saving the chart as a PNG.
- The stats route answers ranges of several years, in place of the limit of 366 days.
- The charts use a built-in palette. The user's own palettes come with S6.

**Done.** `GET /api/v1/stats/daily` takes 1 day to 7320 days (20 years) and answers in buckets of days, weeks or months,
with the ten most played games and the rest as one part. It has its own limits: 2 requests at a time per user, and at
most 4 in all, never more than half of the connection pool
([ADR 0098](docs/decisions/0098-stats-over-long-ranges-buckets-and-the-split-per-game.md),
[ADR 0102](docs/decisions/0102-d4-security-review-and-implementation-details.md)). The Stats page is on the shared chart
of `@gtt/ui`, with the same ranges, bars or lines, a legend and the PNG as the desktop
([ADR 0099](docs/decisions/0099-the-shared-chart-the-chart-palettes-and-the-chart-as-a-png.md)); it reads the week's
start from the browser and downloads the PNG in the browser. Not tested: the page against a running server, the
download and the date fields in Firefox and Safari, a real phone, a screen reader on the chart, histories over 500 000
sessions, a cold disk cache, and several replicas (the limits are per replica).

## S6: Theme and palette sync, and the web theme editor

**Needs:** S5, C5 (the wire types, in a `gtt-common` tag) and the shared editors of D5 in `@gtt/ui`. The desktop side is
D5, which needs the routes of this milestone. The decisions are
[ADR 0096](docs/decisions/0096-theme-sync-and-the-web-theme-editor-are-d5-and-the-releases-come-last.md) § 3.

- Storage and routes for the user's themes, the theme in use and the chart palettes. The server validates every
  document.
- The web UI shows the synced theme and palette, or follows the browser between Dark and Light.
- The full theme editor, the theme list and the palette editor in the web UI.

## S7: The first public release

**Needs:** S5 and S6. All work that must be in the first public release stands before this milestone
([ADR 0096](docs/decisions/0096-theme-sync-and-the-web-theme-editor-are-d5-and-the-releases-come-last.md)).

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
