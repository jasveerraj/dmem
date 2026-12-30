# dmem — "delete memory"

A tiny floating macOS widget (a brain icon) that shows where your **disk** space went and lets you
safely reclaim it: caches, logs, developer leftovers, old downloads, the Trash. It answers
*what can I delete, how much would I get back, and is it safe?*

Pure Rust. No webview, no Electron, no GPU, no network. ~1 MB binary, ~30 MB memory, ~0% CPU idle.

| Card | Expanded | Confirm (dry run) |
|---|---|---|
| ![card](docs/card_amber.png) | ![expanded](docs/expanded_open.png) | ![confirm](docs/confirm_expanded.png) |

## Install

Download `dmem.dmg` from the Releases page, drag **dmem** to Applications and open it.
The app is only ad-hoc signed (not notarized), so the first time use **right-click → Open**, or:

    xattr -dr com.apple.quarantine /Applications/dmem.app

For Mail, Messages, Trash and iOS-backup sizes, grant **System Settings → Privacy & Security → Full Disk Access**
to `dmem.app` and relaunch. Without it dmem still works; those folders just read as 0.
If macOS refuses a folder, the list shows a **Grant access** row that opens that settings page. Quit and reopen dmem after granting.

Or build it yourself (Rust stable, macOS 11+): `scripts/bundle.sh` → `dist/dmem.app` and `dist/dmem.dmg`.

## Using it

- **Brain icon** — click to open, drag to move. **Card** — disk usage, a category bar, and *Reclaimable* (SAFE items only).
- **Review ⌄** — expands a scrollable list of sections (Caches, Logs, Developer, Trash, Downloads, Mail & backups).
  Developer covers Xcode (DerivedData, archives, device support, simulators), Homebrew, pip/uv, npm, pnpm, Yarn, Bun,
  Cargo, Gradle and Maven caches, the VS Code extension download cache, plus Go modules and NuGet packages (REVIEW: needed for offline builds).
  The Hugging Face folder in `~/.cache` is REVIEW too: it holds downloaded models and your login token.
  Tick items, hover a row for *Reveal in Finder*, then **Move to Trash**.
- Double-click the card for a one-line pill. Click the small brain in the header to collapse to the icon.
- The widget remembers its position and mode between launches.
- **Open at login** (bottom of the list, off by default): ticking it writes `~/Library/LaunchAgents/com.dmem.widget.plist`,
  unticking removes it. The row appears only when dmem runs from an installed app, so drag it to Applications first.
  Not in the v0.1.3 download yet.
- Keys: `r` rescan · `Space` toggle section under cursor · `m` mute · `q`/`Esc`/right-click quit (Esc/right-click cancel a confirmation first).

## Safety — read this

- Nothing is ever deleted without an explicit click **and** an in-widget confirmation that previews
  "Would move X · N items". More than 1 GB, or any CAREFUL item, needs a second confirmation.
- The default action is **Move to Trash** (NSFileManager), never `rm`, so items are recoverable.
  Moving to Trash does **not** free space until the Trash is emptied — dmem says so.
- Only **SAFE** items (rebuildable caches/logs) are pre-selected. REVIEW = look first (old downloads,
  Xcode archives). CAREFUL = iOS backups. INFO = report only (Docker image, Ollama models, Rust toolchains, Mail, Messages): no checkbox, never deletable.
- A path can be moved only if it was found by the scan **and** passes an allowlist check (`actions::validate`):
  it must sit under a known cleanup location, and `~/Documents`, `~/Desktop`, `~/.ssh`, Mail/Messages/Keychains,
  system paths, your home folder itself, `..` tricks and symlink escapes are refused.
- **Empty Trash** is the only permanent delete: direct children of `~/.Trash` only, after confirmation.
- Every action is appended to `~/Library/Application Support/dmem/actions.log` (time, action, bytes, path); past 1 MB it rolls over to `actions.log.1`.
- If dmem ever crashes, the reason is appended to `panic.log` in the same folder (local only; nothing is sent).
- Scanning is read-only: one background thread at low priority, never crosses filesystems or follows symlinks.
  Sizes are allocated bytes like `du`. Scan results are cached in `~/Library/Application Support/dmem/cache.tsv`.
- No network access, no auto-delete, no system-file cleaning.

Use at your own risk (see LICENSE). Tests (`cargo test`) exercise the validator, Trash and Empty Trash on temp folders only.

## Known limits (v0.1)

- Deep scan (large/old files, `node_modules`/`target`, duplicates), Time Machine snapshot thinning,
  low-space alerts and a menu-bar item are not built yet.
- Totals use decimal GB like Finder. Purgeable space is counted as free, as Finder does.
- A file with several hard links is counted once within each listed item, but again if it also appears in another item.

## License

MIT. Includes a vendored, patched copy of [softbuffer](https://github.com/rust-windowing/softbuffer)
(MIT/Apache-2.0, see `vendor/softbuffer`) so transparent windows render correctly on macOS.

Notices for the libraries built into the app ship inside the download as `THIRD-PARTY-LICENSES.txt`.
