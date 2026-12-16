# Contributing to Vitaline

Thanks for considering a contribution. This started as a solo side project,
and issues and pull requests are genuinely welcome.

This repository is a mirror: each release arrives as a single commit, and
development happens elsewhere. An accepted pull request is applied there, ships
with the next release, and is credited under [Contributors](#contributors).

## Getting set up

See the [Setup](README.md#setup) and [Running it](README.md#running-it)
sections of the README — `npm install`, then `npm run app` for a dev build
with hot reload.

## Before opening a PR

```bash
cd src-tauri && cargo test && cargo clippy --all-targets -- -D warnings
cd .. && npx tsc --noEmit
```

All three should be clean. There's no separate JS/TS test suite yet — the
Rust side (where all the provider/HTTP logic lives) is what's covered.

CI runs exactly these on both Windows and macOS for every PR. Running them
on one platform is worth doing before you push, but it can't be conclusive:
much of this codebase is `#[cfg]`-gated, so a warning that fails the build on
one platform can be invisible on the other.

## Code style

- Comments and user-facing strings (errors, notifications, UI copy) are in
  English — including test names and inline test data. This project doesn't
  do partial translations; keep it that way.
- Rust code follows `rustfmt` defaults (`cargo fmt`); there's a
  `rustfmt.toml` at the repo root of `src-tauri/`.
- Windows-specific fixes should be `#[cfg]`-gated or CSS-scoped so they
  don't change macOS behavior, and vice versa — the app shares one codebase
  across both platforms on purpose.

## Adding a provider

Each provider (GitLab, GitHub, Azure DevOps) is one module in
`src-tauri/src/` that maps its API's shape onto the shared model in
`model.rs` (`PipelineInfo`, `StageInfo`, `JobInfo`, `MergeRequestInfo`).
`providers.rs` is the dispatch layer that routes a call to the right client
and returns a user-facing error for operations a provider doesn't support.
Look at `github.rs` for the smallest example to copy from.

## Brand assets and the app icon

Logos and icon sources live in `assets/brand/`. The single-colour logotype is
the default: `-black` on light grounds, `-white` on dark ones. The
`-black-blue` and `-white-blue` versions, with blue i-dots, are an alternative
for the same grounds. The in-app logo is the same outline, inlined in
`src/components/Wordmark.tsx`.

To regenerate the platform icons, run these from the repo root. macOS gets its
own source because its icons leave a margin around the tile:

```bash
npx tauri icon assets/brand/app-icon-dark.svg -o /tmp/vitaline-icons
npx tauri icon assets/brand/app-icon-macos.svg -o /tmp/vitaline-icons-macos
```

Copy the files that already exist in `src-tauri/icons/` from the first folder,
then `icon.icns` from the second.

## Reporting a bug

Please include your OS, the app version, and — if it's provider-related —
which of GitLab/GitHub/Azure DevOps. The log file
(`%APPDATA%\dev.vitaline.desktop\vitaline.log` on Windows, shown at the
bottom of the Settings window on either platform) usually has the actual
error.

## Contributors

- **[Taha Çalışkan](https://github.com/Tahaknd)** — widget mode: the second surface
  the app can show its status on, a window you park anywhere and leave open
  instead of a notch you hover over. Also `widget.rs`, which is where to
  look first if you're adding a surface of your own.
