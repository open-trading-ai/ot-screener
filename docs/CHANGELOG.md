# Changelog

All notable changes to OT Screener are documented in this file.

## [Unreleased]

## [0.2.0] - 2026-12-29

### Added

- Optional webhook request signing (`OT_SCREENER_WEBHOOK_SECRET`) with HMAC-SHA256.
- Optional webhook success check on a JSON response field (`OT_SCREENER_WEBHOOK_SUCCESS_FIELD`, `OT_SCREENER_WEBHOOK_SUCCESS_VALUES`).
- Webhook alert module and `scan --webhook` / `--send` CLI flags, with message templates, preview by default and daily deduplication. Example idea by Michael Benjamin (Nyria).
- `scan_to_webhook` example using the webhook module.
- Automatic loading of `.env` by the CLI, MCP server and TUI, plus a `.env.example` file and optional Compose `env_file` support. TOML configuration remains optional.

### Changed

- Webhook URLs must use HTTPS, except local addresses (`localhost`, `127.0.0.1`, `[::1]`). Redirects are not followed.

### Fixed

- Webhook delivery continues with the remaining alerts after a non-success HTTP response or a network error; failed alerts are reported and not recorded, and an error is returned at the end.
- Docker entrypoint builds on Windows and other non-Unix platforms.
- `in_range` and `not_in_range` list filters now send each item as a separate value, instead of a single nested list that the scanner rejected; other operators keep list values whole.
- Docker entrypoint no longer starts the MCP sidecar for TUI help or version flags.
- Empty `OT_SCREENER_MCP_ADDR` no longer overrides the default MCP bind address.
- Webhook debug output redacts the destination URL.
- Daily webhook deduplication uses the UTC day of each delivery.
- `scan_to_webhook` loads `.env` before reading example settings.

## [0.1.0] - 2026-12-29

### Added

- Initial release of OT Screener (`ot-screener` library, CLI, MCP server, and Ratatui TUI).
- Pluggable `DataSource` trait with `HttpSource` (runtime-configured endpoint, path template, headers, timeout) and `FileSource` (local CSV/JSON fixtures).
- Runtime configuration via `ot-screener.toml`, `OT_SCREENER_*` environment variables, and CLI flags.
- Runtime-loaded JSON field catalog with a minimal built-in neutral catalog and sample fixtures.
- Generic filter/sort engine, technical analysis helpers, and terminal/table formatting.
