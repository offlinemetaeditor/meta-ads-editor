# Meta Ads Offline Editor

An offline editor for Meta (Facebook/Instagram) ad accounts, written in Rust, in the spirit of Google Ads Editor:

1. **Download** an ad account (campaigns, ad sets, ads and the creatives they use, plus its pixels, custom
   conversions and audiences).
2. **Edit offline**: names, statuses, budgets, bids, schedules, targeting, creative texts, duplicates, new entities, bulk changes, CSV round trips.
3. **Check** every change with Meta (`validate_only`: Meta runs all its checks and applies nothing).
4. **Upload** the changes back.

Two programs share one engine:

| Binary | What it is |
|---|---|
| `mae-gui` (`mae-gui.exe` on Windows) | Desktop editor: tabs, favorites bar, account tree, table per level, field inspector, bulk bar, push preview, Events Manager and Audiences windows, and an Analytics mode with what each item spent and got in a period. |
| `mae` (`mae.exe`) | Command line: the same operations, scriptable. `mae mcp` serves them to AI agents (see [AI agents (MCP)](#ai-agents-mcp)). |

## Windows, macOS and Linux

The editor runs on all three, from the same code:

| | Windows 10 and 11 | macOS 11 or newer (Apple Silicon and Intel) | Linux (x86-64, glibc 2.35+: Ubuntu 22.04, Debian 12, Fedora, Mint…) |
|---|---|---|---|
| Download | `meta-ads-editor-<version>-windows-x86_64-setup.exe` (installer) or `…-portable.zip` (`mae-gui.exe` and `mae.exe`) | `meta-ads-editor-<version>-macos.zip`: **Meta Ads Offline Editor.app** (both programs inside, for both kinds of Mac) | `meta-ads-editor-<version>-linux-x86_64.tar.gz` with `install.sh` |
| Install | Run the installer (for everyone or only you; it can put `mae` on the PATH), or unzip the portable anywhere | Drag the app to Applications | `./install.sh`: programs in `~/.local/bin`, apps-menu entry and icon, no root (`--uninstall` removes them) |
| Token stored in | Windows Credential Manager | the login Keychain | the Secret Service keyring (GNOME Keyring, KWallet, KeePassXC) |
| Your data | `%LOCALAPPDATA%\meta-ads-editor` | `~/Library/Application Support/meta-ads-editor` | `~/.local/share/meta-ads-editor` |
| Shortcuts | Ctrl | Cmd (⌘), with three exceptions, see [Keyboard shortcuts](#keyboard-shortcuts-gui) | Ctrl |

**First start on a Mac.** The app is not notarized by Apple, so the first double-click says it can't be checked:
open **System Settings → Privacy & Security** and click **Open Anyway** (once). The command line is inside the app;
to type just `mae`, add to `~/.zshrc`: `alias mae="/Applications/Meta Ads Offline Editor.app/Contents/MacOS/mae"`. The first time `mae`
reads a token that the app saved (or the other way round), the Mac asks to allow it: **Always Allow**.

**On Linux** the editor needs a running keyring to remember the token (every GNOME, KDE, Cinnamon or Xfce desktop has
one); without one, log in each time or set `META_ACCESS_TOKEN`. File dialogs use the desktop's portal
(`xdg-desktop-portal`), and HTTPS uses the system's OpenSSL 3.

## Build

Rust 1.97 or newer, on the system you build for:

```sh
cargo build --release
# target/release/mae and target/release/mae-gui (.exe on Windows)
```

- **Linux** also needs `pkg-config` and OpenSSL's headers: `sudo apt install pkg-config libssl-dev` (Fedora:
  `pkg-config openssl-devel`).
- **macOS** needs Xcode's command line tools (`xcode-select --install`).

Packages, as listed above, come from `packaging/`: `pwsh packaging/windows/package.ps1` (the installer needs
[Inno Setup 6](https://jrsoftware.org/isinfo.php): `winget install JRSoftware.InnoSetup`),
`bash packaging/macos/package.sh` (on a Mac; both chips in one app, signed ad hoc, or with your Developer ID in
`SIGN_ID`), `bash packaging/linux/package.sh`. Each writes to `dist/`. Build the Linux package on the oldest
distribution you want to support (its glibc is the minimum). The GitHub workflow `.github/workflows/build.yml` runs
clippy, the tests and the three packages on Windows, macOS and Ubuntu 22.04 for every push, and keeps the packages as
downloads.

Use the release build. A debug build (`target\debug\mae-gui.exe`, what `cargo test` leaves behind) draws a
frame in ~22 ms against ~3 ms (an account with 2,006 ads), so hover feels sluggish; its window title says
"debug build". Dependencies are optimized in debug builds too (`[profile.dev.package."*"]`), which helps tests.

**Logo:** `assets/logo.svg` (a white M whose first stroke is a green check, on a glossy blue tile). `assets/logo-64.png` is the icon of the windows (title bar, taskbar, Alt+Tab;
`app_icon` in gui.rs) and `assets/mae.ico` (16 to 256 px) is put in `mae.exe` and `mae-gui.exe` by `build.rs`
(`embed-resource` with the Windows SDK's `rc.exe`), so Explorer and shortcuts show it. Without a resource compiler
the programs build without the icon. `assets/mae.icns` is the Mac app's icon for macOS 11 to 15 (16 to 1024 px, Retina sizes included; Apple's grid, an 824 px rounded square in 1024, made by `packaging/macos/mac_icon.py` from the full tile), and `packaging/macos/AppIcon.icon` (the square tile, in the format of Xcode 26's Icon Composer) is the icon on macOS 26, compiled by `package.sh` with Xcode's `actool`; without it macOS 26 shows the icon small in a gray frame,
and `assets/logo-256.png` with `logo.svg` are the Linux apps-menu icon. To change the logo, replace these files (all
are made from the SVG, e.g. `rsvg-convert -w 1024 -h 1024 logo.svg -o logo-1024.png`, then
`magick logo-1024.png -define icon:auto-resize=256,128,96,64,48,40,32,24,20,16 mae.ico`; the .icns holds PNGs of
16 to 1024 px in the elements `icp4`…`ic14`).

**Frame times:** start the editor with `MAE_PERF=1` and the title shows the last frame's time and the slowest one,
with the part of the window that took longest (`max 51.5 ms in properties`). Frames slower than 16 ms are printed
to stderr with their parts (messages, menu, tabs, toolbar, favorites, activity, tree, properties, table, windows,
changes). Spikes that land on a different part each time are the machine (other programs using the CPU), not the
editor's work.

## Access token

On first run (and after you log out, or from **File → Connect account…**) a **welcome screen**
helps you connect a Meta access token — the `EAA…` string the editor uses to reach your ad
accounts. Its main button is **Log in with Facebook**; the token page and a paste field sit
under it, and the other ways under "Other ways to connect":

- **Log in with Facebook (recommended).** No copy and paste: approve the editor in your browser
  and the token comes back to the editor by itself, the editor window comes to the front, and
  the token is stored in the system's password store. The login goes through the editor's own
  Meta app, Offline Ads Editor (`login::EDITOR_APP_ID`, with the Facebook Login for Business
  configuration `login::EDITOR_CONFIG_ID`), or your own app in Settings. It asks for
  `ads_management`, `ads_read`, `business_management`, `pages_show_list` and
  `pages_read_engagement`. The editor opens Meta's login dialog; after you approve, Meta returns to
  the [login server](login-server/README.md)'s page, which forwards the answer to a listener on
  `127.0.0.1`. The editor redeems the code with PKCE (no secret in the editor), and the login
  server, the only place holding the app secret, extends the token to about 60 days. If the server
  can't, you keep a 1–2 hour token and the status line says so. With your own Meta app and its
  secret stored in Settings, the editor does both steps itself. From the command line:
  `mae token connect`. When the token or Meta's 90-day data access ends within 14 days, the
  toolbar shows "⚠ Login ends in N d": click it to log in again.
- **The token page**, for when the token can't come back by itself (a browser on another
  computer, or one that can't reach `127.0.0.1`): log in on the
  [token page](https://offline-ads-editor.lucas1gorgal.workers.dev) (the login server's,
  through the same Meta app). It shows a ~60-day token to copy: paste it under the login
  button and save it or use it for this session only, or pipe it into `mae token set`.
- **Connect through your browser (no copy-paste).** The editor opens a small page it serves on
  `127.0.0.1` with a one-click **bookmarklet**. Drag it to your bookmarks bar, generate a token in
  the Graph API Explorer, and click the bookmark on that page — it posts the token straight back to
  the editor. A random nonce in the bookmark means only your click can hand a token over, and nothing
  reaches the network off your machine. From the command line: `mae token connect --bookmark`
  (or plain `mae token connect` when no Meta app is set up).
- **An environment variable or the system's password store** for power users (see below).

Once connected, the editor looks the token up in this order (it is never printed or written to disk):

1. Environment variable `META_ACCESS_TOKEN` (name configurable with `MAE_TOKEN_ENV`).
2. The system's password store (`src/keychain.rs`), under the name `Meta-Long-Lived-Access-Token` (change it in
   Settings, or with `MAE_SECRET_NAME`):
   - **Windows Credential Manager**, as the generic credential `ps:Meta-Long-Lived-Access-Token`. That is the
     format of PowerShell SecretManagement's Credential Manager vault (`SecretManagement.JustinGrote.CredMan`), so
     scripts with such a vault read the same token: `Get-Secret Meta-Long-Lived-Access-Token -AsPlainText`. The
     editor itself needs no PowerShell module.
   - **macOS Keychain**: a password with service `meta-ads-editor` and account `Meta-Long-Lived-Access-Token`
     (`security find-generic-password -s meta-ads-editor -a Meta-Long-Lived-Access-Token -w`).
   - **Linux Secret Service** (GNOME Keyring, KWallet, KeePassXC): attributes `service=meta-ads-editor`,
     `username=Meta-Long-Lived-Access-Token`
     (`secret-tool lookup service meta-ads-editor username Meta-Long-Lived-Access-Token`).

A token pasted or brought in "for this session" is used until the editor closes; **Save** (welcome
screen or Settings) stores it in the password store so it is found next time.

The token needs `ads_read` to download and `ads_management` to upload.

HTTPS uses the system's certificates (schannel on Windows, Security.framework on a Mac, OpenSSL on Linux), so
antivirus HTTPS inspection with a locally trusted root works.

## Command line

```text
mae accounts                         list ad accounts the token can see (* = downloaded, [business portfolio])
mae pull <act_id> [--archived] [--campaign ID ...]
mae status | mae diff                pending changes (summary / field by field)
mae limits                           the account's API limits now (one light call)
mae stats [campaigns|adsets|ads|account] [--period last_7d|today|this_month|2026-11-01..2026-11-13]
          [--sort spend|results|cpr|impressions|reach|clicks|ctr|cpc|cpm|leads|purchases|roas] [--limit N] [--refresh]
                                     what they spent and got, read from Meta (Analytics mode's numbers;
                                     numbers kept a moment ago are shown without a call, --refresh asks again)
mae ls adsets [--parent ID] [--search txt] [--changed]
mae show <id>
mae set <id>[,<id>...] status=PAUSED daily_budget=50,00 name="New name"
mae text <ad_id> primary_text "New copy"     (headline, description, link, call_to_action; that ad only)
mae text <creative_id> primary_text "New copy"     (every ad that uses the creative)
mae media <ad_id>                                  (its lines of media per placement)
mae media <ad_id> <line|all> <image hash|video id> (put an image or video on a line)
mae budget <ids> +20%  |  -10%  |  =75,00
mae duplicate <id> [--deep] [--into <parent>]
mae new campaign | mae new adset --parent <campaign> | mae new ad --parent <adset>
mae delete <ids>  |  mae revert <ids>  |  mae revert --all
mae export adsets adsets.csv  →  edit in Excel/Sheets  →  mae import adsets.csv
mae check                            Meta validates every change, applies nothing
mae push [--yes] [--force] [--delay-ms 300] [--only ids]   (--only: those items and the new ones they need)
mae library [--refresh]              pixels, custom conversions, audiences (and where they are used)
mae events [pixel_id] [--days 7] [--refresh]   event counts of a pixel, read from Meta (counts read in the
                                     last 30 minutes are shown without a call)
mae audience <id>                    an audience's type, size, status, rule and the ad sets using it
mae audience <id> include|exclude|remove <adset ids>   local edit of their targeting
mae token connect [--no-save] [--bookmark]   log in with Facebook (or the bookmark page), then store the token
mae gui
mae mcp [--allow-push]               the editor as an MCP server for AI agents (stdio)
```

Pick the account with `-a act_123` (or `MAE_ACCOUNT`); with a single downloaded account it is chosen automatically.

## AI agents (MCP)

`mae mcp` is an [MCP](https://modelcontextprotocol.io) server on stdio: Claude Code, Claude Desktop and other MCP
clients can download an account, read it, change it and have Meta check the changes, with the same rules as the
editor (a creative edit gives that ad its own copy, money in normal units, conflicts kept). What an agent changes
stays pending in the local copy, and the editor window, if open on that account, shows it within a second or two;
**Ctrl+Z** there takes it back out.

Add it to Claude Code (once, for every project):

```powershell
claude mcp add --scope user meta-ads-editor -- "C:\Program Files\Meta Ads Offline Editor\mae.exe" mcp
```

(on a Mac the program is `"/Applications/Meta Ads Offline Editor.app/Contents/MacOS/mae"`, on Linux
`~/.local/bin/mae`), or to any client that reads an `mcpServers` file (Claude Desktop's `claude_desktop_config.json`,
in `%APPDATA%\Claude` on Windows and `~/Library/Application Support/Claude` on a Mac; a project's `.mcp.json`):

```json
{
  "mcpServers": {
    "meta-ads-editor": {
      "command": "C:\\Program Files\\Meta Ads Offline Editor\\mae.exe",
      "args": ["mcp"]
    }
  }
}
```

The server uses the same token as the editor (environment variable or the system's password store) and never shows
it. `-a act_123` before `mcp` sets the account used when a call names none.

| Tools | What they do |
|---|---|
| `list_accounts`, `account_summary`, `list_items`, `get_item`, `field_guide` | Read the local copy: accounts, items with status, delivery, budget and pending changes, every field of an item (an ad's texts, media per placement, page and Instagram account), which fields take which values. |
| `set_fields`, `set_status`, `change_budget`, `rename`, `set_ad_media`, `edit_targeting`, `duplicate`, `create_item`, `import_table`, `revert` | Change it, as local pending changes. |
| `pending_changes`, `check_changes` | Review what a push would send, field by field, and have Meta validate it (validate only). |
| `download_account`, `library`, `audience`, `pixel_events`, `search_targeting`, `preview_link`, `api_usage`, `export_table` | Download or refresh, pixels and audiences, targeting search, Meta's preview link, API limits, a table to save. |
| `push_changes` | Only with `mae mcp --allow-push`. |

What an agent asks for again in a session costs no new calls to Meta: `search_targeting` answers a search it already
made, `list_accounts` with `online` keeps the accounts on Meta for 10 minutes, `pixel_events` answers from the
account's copy for 30 minutes (`refresh: true` reads Meta again), and `api_usage` uses a reading of the last minute.
`download_account` says how many calls it spent (`api_calls`) and when the copy was downloaded: every reading tool
answers from that copy, so agents need not download again to read.

**Pushing stays with you by default**: in the editor window or with `mae push`. With `--allow-push`, `push_changes`
needs the `plan_id` that `pending_changes` returned, and refuses when the pending changes are no longer exactly
those (someone changed something after the review): the agent has to show the new list again. Clients still ask you
before each call to it, unless you allowed the tool for good.

The protocol: one JSON-RPC message per line, both the 2026-07-28 revision (no handshake: `server/discover`, the
version in each request's `_meta`) and the earlier ones that start with `initialize`. Calls run one at a time;
`notifications/cancelled` stops a download, check or push after the request in flight, and calls that pass a
`progressToken` get `notifications/progress` with the editor's log lines. Code in `src/mcp.rs` (protocol) and
`src/mcp/tools.rs` (tools), tests in `tests/mcp.rs`.

## How it works

**Workspace.** Each account is one JSON file in `workspaces/act_<id>.json` inside the data folder
(`%LOCALAPPDATA%\meta-ads-editor` on Windows, `~/Library/Application Support/meta-ads-editor` on a Mac,
`~/.local/share/meta-ads-editor` on Linux; override it with `MAE_DATA_DIR`). Every entity stores `base` (the server value at the last sync) and
`local` (your version). Pending changes = the fields where they differ. New entities get temporary ids
(`new_1`, …) until they are created.

**Download speed.** Campaigns, ad sets and ads are fetched in parallel; ads carry only their creative's id and
name. Each creative's content is then fetched once (50 per request, 4 requests at a time), however many ads
share it, and never again on later downloads: Meta does not change a creative's content, only its name.
`instagram_permalink_url` is not requested (Meta takes ~4 s per 100 creatives to compute it). Measured on an
account with 1,990 ads and 1,032 creatives: first download 22 s (was 3.5 min), file 9 MB (was 33 MB). A download
of some campaigns reads them through the account's edge, 50 per call, and the pages and Instagram accounts the ads
run as come with their names and profile pictures in one call (`act/promote_pages`); one by one only those that are
not among them.
**API limits.** Every Meta answer carries usage headers: `x-business-use-case-usage` (per ad account, with Meta's
own wait when it blocks, `estimated_time_to_regain_access`), `x-ad-account-usage` and `x-app-usage`. The editor:
- keeps each account's latest reading and shows it after the account name: "API 52%" (amber from 75%, red from
  90%; the tooltip lists every counter, calls, CPU time and processing time, Meta's access tier, and how many calls
  the window sent since it opened);
- slows down from 75% (2 s between calls; 8 s from 90%);
- stops at the limit (codes 4, 17, 32, 613, 80000–80014): the run ends at once and keeps what it did, and the
  message gives Meta's wait ("calls work again in about 23 min, around 18:42"); the toolbar shows
  "API limited until 18:42";
- waits out Meta's short per-endpoint limits ("1 calls per 30 seconds", #613) and sends the call once more;
- remembers the page size Meta accepted after asking for less data, so the next read of that edge does not repeat
  the refused page (refused calls count too).

`mae limits` reads the account's limits now, with one light call. An app on Meta's `development_access` tier has
much lower limits than `standard_access`: each ad account gets a score of 60 every 5 minutes, a read costing 1 and
a write 3. Meta counts every call of a batch (`batch=`) and every id of `?ids=` on its own, so the editor saves
calls by not asking again for what it has, by reading many objects with one filtered listing (`filtering` with
`id IN`, 50 per call), and by making fewer writes. Downloads, checks and pushes end their summary with how many
calls they sent ("…; 12 calls to Meta"); with `MAE_LOG_REQUESTS=1` every call is written to `requests.log` in the
data folder (time, kind such as `GET act/insights`, parameter names, outcome, usage), never parameter values.
Downloads and uploads can be cancelled (✖ Cancel in the GUI); a download cancelled or rate-limited while fetching
creatives keeps everything else, and the next download fetches the missing creatives.

**Several programs on one account.** The editor window, `mae` and AI agents (`mae mcp`) can have the same account
open. A save never writes over what another program saved since it read the file: the new content goes to a file
of its own, and right before it replaces the account's file the editor checks that nobody saved in between
(modification time and size). If someone did, their changes are merged in first, item by item and field by field;
where both changed the same field, the side saving keeps its value (and says so), and an item it changed that the
other side pushed or reverted meanwhile is dropped rather than created twice (`model::merge`, with tests). The
window looks at the open account's file about once a second and brings in what changed, without touching unsaved
edits or a field being typed in; Ctrl+Z takes those outside changes back out, unless they were a download or a push.

**Download is a 3-way merge.** Downloading again keeps your local edits: fields you changed keep your value, everything
else takes the server value. If the server changed the same field, you get a conflict notice (your value is kept).
Entities that vanished from the server are removed unless they have local edits. If the account's file on this
computer exists but cannot be read, the download stops instead of replacing it (and its local edits) with a fresh
copy; the log says which file to move away.

**Upload order and ids.** Operations run campaigns → ad sets → creatives → ads, so new children can point at new
parents; temporary ids are replaced by the real ones as they are created. The workspace is saved after every
successful write, so an interrupted push can simply be run again. A new creative made for one new ad goes inside
that ad's create call (Meta takes the creative's spec in `creative` and gives its id back in the same answer): one
write instead of two, and ✔ Check validates the ad and its creative together, which it could not do before the
creative existed. Both still show as their own lines in the results.

**Choosing what to push.** The upload window (⬆ Push, Ctrl+P) lists the changes as a tree: campaigns by name, their
ad sets, their ads, each with what it changes field by field (an ad's texts, media, page and Instagram account as
such, not as the new creative made for them). Every row has a box; untick what should wait, and it stays pending for
a later push. A campaign's or ad set's box ticks or unticks everything inside it (half-filled when only part is
ticked). What a ticked item needs goes with it: a new ad brings its new ad set and campaign, and an ad its new
creative. Unticking a new campaign or ad set unticks what is created inside it, since that cannot be created without
it. "Check the selected first" validates only the ticked items. What you untick stays unticked while the editor runs,
and the window follows changes made while it is open. `mae push --only <ids>` works the same way: those items and
what they need.

**Check and discard (Push ▾).** The ▾ at the right end of ⬆ Push opens a menu: **✔ Check changes (validate only)**
(Ctrl+K), then **Discard changes** by group: All changes, Campaigns, Ad sets or Ads, each with its count (a
creative's change counts as its ad's). A group opens the discard window with its changes ticked: the same tree as
the upload window, where a ticked box is thrown away. The boxes on top tick or untick a whole group, and any row can
be ticked by hand. Discarding a new campaign or ad set takes what was created inside it (it cannot stay without
it); keeping a new ad keeps its new ad set and campaign. "↺ Discard N changes" puts each ticked item back as it is
on Meta and removes the ones never pushed; Ctrl+Z brings them back. Ticking everything also discards changes the
upload would skip (inside a campaign or ad set that is deleted on push). Code: `draw_push_menu` and
`draw_discard_window` in `src/gui.rs`, `push::Tick` in `src/gui/push.rs`, `theme::split_button`.

**Conflict check.** Before uploading, the editor re-reads the entities it is about to change. If someone changed
the *same field* in Ads Manager since your download, that change is skipped (shown as CONFLICT) unless you use
`--force` / "Overwrite even if changed on Meta". That read, and the one after the push that brings Meta's own
version of what changed, list 50 items per call; creatives are read through the ads that use them, as a download
does.

**A creative is part of its ad**, as in Ads Manager: the GUI has no Creatives level, and an ad's Properties have
an **Ad creative** section (primary text, headline, description, website URL, call to action, URL parameters, and the
story / asset feed / enhancements specs under Advanced). Editing it changes **only that ad**, even when several ads
share the creative: Meta does not let anyone edit an existing creative, so the ad gets its own copy, created on push
(the ad goes through review again). Put the content back as it was and the ad uses its original creative again, so
nothing is uploaded. Reverting or deleting the ad drops its copy. "Use the content of another ad" gives an ad the
same content as another one (how an ad in an empty ad set gets content). The toolbar counts an edited ad as one
change. Edits made to a creative itself (by `mae text`, a creatives CSV or older versions of the editor) are
turned, when the account opens, into a new creative that all the ads that used it switch to, as a push would do.
Thumbnail links are refreshed from the server right before a copy is created when they would expire within a day
(Meta's signed CDN links say when, in their `oe` parameter); links still good are sent as they are.

**Media per placement.** The Ad creative section starts with **Media**: one line per group of placements, as Ads
Manager builds them (an asset feed whose labeled images and videos are matched to placements by
`asset_customization_rules`), e.g. "Stories & Reels" (9:16) and "Everything else" (feeds…), plus "Right column &
search" where Ads Manager made one. Pointing at a line lists its placements. **Change ▾** / **Choose ▾** opens a
picker: the images and videos the account's downloaded ads use (offline, with thumbnails and sizes), and, after
"Load the account's library from Meta", its newest 100 images and 100 videos (read only); filter by name, images or
videos. A change goes into the ad's own copy of its creative, like a text edit, and the changes column says "media".
An ad with one image or video for every placement shows "All placements" and **Different media for Stories &
Reels**, which splits it into the two lines (a single-image ad keeps its texts). Creatives where Meta picks among
several media (dynamic creative) and ads that use an existing post are shown, not changed, here. `src/media.rs`
holds the rules, with tests. On create, labels go by name (Meta assigns their ids), empty texts are left out, and
each video gets a fresh cover image (Meta's preferred thumbnail). Checked with Meta (validate only, 13/11/2026): a
new ad with a video per line, and a copy of an existing per-placement ad with its text and one video changed.
Uploading files from the computer is not supported yet: pick what is already in the account (e.g. uploaded in Ads
Manager).

**New ads start empty**: texts, link and media to fill in, with the two media lines (Stories & Reels, everything
else). They run as the ad set's other ads do (same page and Instagram account, URL parameters, creative enhancements
and tracking), or as the account's most used page when the ad set has no ad. "Use the content of another ad" still
copies an ad's content.

**Meta API quirks handled.**
- Budgets are in the currency's minor unit; the UI shows/accepts `50,00` or `50.00` (zero-decimal currencies such as PYG and JPY are whole units).
- Unused budgets come back as `"0"` and are never sent back; ad sets under a campaign budget never get their own.
- `standard_enhancements` (deprecated, refused on create) is removed from copied creatives.
- `custom_audiences` in targeting is sent as `[{"id": …}]` only.
- Signed CDN thumbnail URLs change on every request and are ignored when comparing.
- Duplicates start PAUSED and drop start/end dates that are already in the past.
- Rate limits (codes 4, 17, 613, 800xx) stop the run immediately with the rest left pending: Meta locks the account for 15–30 minutes and retrying makes it worse.

## Settings

`⚙` in the toolbar (or File → Settings). Saved in `settings.json` in the data folder and used by `mae` too.

- **Meta account:** test the token (Facebook user, app, permissions, expiry and data-access date), replace it
  (saved in the system's password store, or used for this session only), **log out** (the editor stops using the
  token; it stays stored for your other tools) and log back in. "Delete the stored token" removes it from the
  password store for every tool, after a confirmation. You can also change which environment variable and which
  name in the password store the token is read from. At each start, and when a token just tested is saved, the
  last test of that same token from the last 24 hours stands (no call to Meta): it is kept in `settings.json` with a
  SHA-256 of the token, never the token; "Test token" always asks Meta, and a token revoked meanwhile shows at the
  first real call. The ad accounts on Meta are read once a session ("⟳ Reload" in the Accounts window reads them again).
- **Log in with Facebook:** your own Meta app's ID (empty = the editor's app), a Facebook Login for Business
  configuration ID for business apps, the return address and the login server, and your app's secret
  (stored in the password store as `Meta-App-Secret`).
- **Download and upload:** Graph API version, include archived by default, pause between writes.
- **Appearance:** theme (follow the system, light, dark, **Frutiger Aero**), the system's font, zoom.
- **Data:** data folder, preview image cache size and clear.

Command line: `mae token status` (masked token, user, app, permissions, expiry), `mae token set` (reads the token
from stdin: `Get-Clipboard | mae token set` on Windows, `pbpaste | mae token set` on a Mac),
`mae token connect` (log in with Facebook; `--bookmark` for the bookmark page), `mae token logout`, `mae token login`,
`mae token delete --yes`. The token goes to the password store through its own API, never through another program,
a command line or a file. Settings files from older versions keep working (their PowerShell `secret_vault` is no
longer needed, and `segoe_ui` reads as `system_font`).

**Frutiger Aero** is a Windows 7 look: a sky-blue backdrop with light waves and bubbles behind rounded,
translucent glass panels, see-through glossy menu/tool bars, Windows 7 gradient buttons, Explorer-style table
headers and selection, and the system's font (Segoe UI on Windows).

The font option uses the system's own interface font: Segoe UI from `C:\Windows\Fonts` on Windows ("Windows
font"); on a Mac and on Linux, the font the system names for its interface (SF Pro on a Mac; on Linux fontconfig's
`system-ui`, else its sans-serif, e.g. Ubuntu, Cantarell or DejaVu Sans), found with `fontique`, the library eframe
already uses for fallback fonts. Settings shows its name. (The Windows 95 and XP themes were removed on
13/11/2026: their panels drew wrong at the right border. Settings that still name them open in Frutiger Aero.)

**Readability.** Secondary and status text (hints, ids, active/paused, pending changes, errors) use colors chosen
per theme for a contrast of at least 4.5:1 on that theme's backgrounds (`theme::Palette`; the old fixed colors
measured 1.2–2.1:1 on Aero glass). On a selected row or tree entry the text takes the
selection's color, and small text is 10.5 px instead of egui's 9. Icons come from Segoe UI Emoji (in color) and
Segoe UI Symbol, loaded with a measured vertical correction so they sit on the text's center line in every theme.
On a Mac and on Linux, eframe finds them in the system's own fonts (Apple Color Emoji, Noto Color Emoji, DejaVu
Sans), also in color.

**Clickable things show the hand cursor** (buttons, tabs and their ×, menus, the status switch, chips). Dialog
windows have their own title bar and a real close box: Windows 7's red button in Aero, red when pointed at in
Light and Dark.

**Above the rows, two lines.** First the level tabs with their "N selected ✖", then the row count and the search.
The count turns red while rows are hidden — "Showing 6 of 11 rows ✖" — its tooltip says by what (search, Show,
column filters, archived/deleted hidden), and a click shows all rows. Second line: ➕ New, the actions for the
selected rows (only while some are selected, so nothing moves), and View ▾ / ⚙ Columns at the right end. View ▾
holds Show, Hide archived/deleted, the filter boxes and "Sort back to Meta's order". On a narrow table both lines
wrap: every button goes to the next line rather than out of sight.

**On a laptop's screen.** The window opens at 1480×900 points, maximized where that does not fit. The tree and
Properties start at a share of the screen's width (290 and 430 points on a 1920-point screen, about 190 and 320 on a
1280-point laptop) and never squeeze the table below about half the window; drag a panel's edge shut, or untick it
in the View menu, to hide it (drag the thin edge back, or tick it, to bring it back). On a screen under 1000 points
tall the Log / Results panel starts folded to its line, which keeps the status: ▴ or a click on Log / Results opens
it, ▾ folds it, and a Check or a Push opens it on its results; the choice is remembered (`view.json`). Without
favorites, "⭐ Add to favorites" waits at the end of the tab strip instead of taking a line. In the toolbar the
buttons come first and the account's details are cut short with … rather than running under them. Dialogs never
grow past the window: what does not fit scrolls under their title. `MAE_SCREEN=1280x720` makes the editor act as if
the screen were that size, to try this on a bigger one.

**Buttons have three weights.** Framed buttons are the main actions: ▶ Activate / ⏸ Pause for the selection (only
the one that would change something), ➕ New campaign / ad set / ad at the start of the second line, ➕ New ad set
or ad in Properties, and ⬇ Download / ⬆ Push in the toolbar (Push takes the theme's accent color when there
are changes to send; its ▾ part holds Check and Discard). Secondary
actions are flat until you point at them, like the command bar of Windows Explorer: Budget ▾, Duplicate ▾,
Rename ▾ and More ▾ (Archive, Export selection to CSV) in the selection bar; Duplicate ▾ and ↺ Revert in
Properties; Accounts, Audiences, Events Manager and ⚙ in the toolbar; the favorites. 🗑 Delete is red and comes
last among the selection's actions. "N selected ✖" on a level tab clears that level's selection.

**Selection limits the levels below, as in Ads Manager.** Select campaigns and the next tabs read "Ad sets for 2
campaigns" and "Ads for 2 campaigns" and show only theirs; select ad sets too and the Ads tab reads "Ads for 3 ad
sets". Each level keeps its own selection when you switch tabs; "2 selected ✖" next to a tab clears that level's
(an ad set selected under a campaign that is no longer selected stops counting). A click on a row selects only it
at that level; Ctrl/Shift+click selects several. The tree on the left shows the selected campaigns and ad sets:
clicking one selects only it (an ad set with its campaign) and opens the level below; Ctrl+click adds or removes
it. "➕ New ad set / ad" goes into the one selected campaign / ad set; a tab's tooltip names the campaigns or ad
sets that limit it. `view::ParentFilter` holds the rule, with tests. Tabs saved with a campaign or ad set picked in
the old tree open with it selected.

## Ad previews (GUI)

- **Preview card** in an ad's Properties: who the ad runs as, primary text, the image or video frame
  (all of them, as clickable thumbnails, for flexible creatives), link domain, headline, description and CTA.
  **Facebook | Instagram** at its top switches between the page (on Facebook) and the Instagram account (on
  Instagram; an ad without one shows the page there, as Meta does), with their real profile pictures
  (their links come with the names when the download or the page picker reads `act/promote_pages`; otherwise
  `GET /{page}?fields=picture.width(160).height(160)`, `GET /{instagram id}?fields=profile_picture_url`), cached
  in `thumbs\` and renewed through the Graph API when Meta's link expires. A page whose name is unknown shows as
  "Page <id>", never as the ad account's name.
- **Preview column** (thumbnail) in the Ads table; hide it in ⚙ Columns.
- **Who the ad runs as:** Properties shows the ad's **Facebook page** and **Instagram** account (@username), right
  under its name, and both can be changed, as in Ads Manager's Identity section. **Facebook page ▾** lists the pages
  the ad account can advertise as (`act/promote_pages`, asked the first time the menu opens); picking one also sets
  that page's own Instagram account. **Instagram ▾** offers the page's account, the accounts other ads of the account
  use, and "Use the Facebook page". A change gives the ad its own copy of the creative (created on push, like a text
  edit); ↺ puts back what the ad has on Meta, and the ad then uses its original creative again. Ads that use an
  existing post keep the page and account they were posted with. The Page and Instagram columns show them by name
  too. Usernames are looked up when the account is downloaded (`GET /{instagram id}?fields=username`), or once when
  an ad shows an account the download did not name yet. The pickers are menu buttons rather than combo boxes:
  egui's combo boxes cannot be opened by screen readers or UI Automation. The campaign and ad set an ad (or ad set) belongs to are under **Details**, closed unless it is new.
- **Meta's preview ▾** (Facebook feed, Instagram feed, Stories, Reels) opens Meta's own rendering in the
  browser. An ad whose creative you edited is previewed from your local version (`generatepreviews`), so you can
  check new copy before pushing. Command line: `mae preview <ad or creative id> [--format INSTAGRAM_STORY] [--open]`.

Images download in the background and are cached in `thumbs\` in the data folder under stable keys (creative id,
image hash, video id), so anything seen once shows offline. Meta's image links are signed and expire; when every
stored link fails, a fresh one is requested from the Graph API. A link whose `oe` says it expired is not even tried.
Images by hash whose links expired are looked up together: those asked for within 200 ms go in one
`adimages?hashes=[…]` call (up to 50), and the fresh links are kept in the account for the next start. A link
Meta gave once serves every size and view of the same image for the session (the table's thumbnail and the big
preview). Flexible creatives store only a 90×160 video frame, so the big preview asks for the video's full-size
cover, only when the image is smaller than the size shown (the media picker's 320-pixel tiles of a big image do not
ask) and not right after its link was looked up (the same answer). Download looks up image URLs (`adimages` by
hash) and page names once per new creative/page.

## Columns, sorting and filters (GUI)

- **Row under the mouse** is highlighted by position (`RowHover` in gui.rs), in the main table and in Audiences.
  egui_extras' own highlight follows `Response::hovered`, which goes to the name or button under the pointer rather
  than to the row, and appears one frame late (on the next mouse event): rows blinked.

- **⚙ Columns** (above the table): show, hide and reorder the columns of each level. Besides every field there are
  derived columns: budget, budget level, conversion event, pixel, locations, age, gender, Advantage+ audience,
  placements, custom audiences, attribution, number of ad sets/ads, and on ads their primary text, headline,
  description, link, CTA, URL parameters, format, media count, enhancements, page and Instagram account, pending
  changes, last error. "Creative name" and "Creative ID" are there too, hidden by default.
- **Sort:** click a column title: the first click sorts (text A→Z, numbers and dates biggest or newest first, costs
  cheapest first), the next reverses, the next goes back to Meta's order. Empty values always go last.
- **Filter:** View ▾ → "Filter boxes under the column titles" (they also show while a column filter is on), then
  type under a title. `text` contains · `!text` does not contain · `=text` exactly · `>50` `>=50` `<10` `<=10` for
  numbers (budgets in currency units) · `empty` / `!empty` · `a|b` either one. View ▾ → Show adds quick filters
  (active, not active, in review / with issues, pending changes (also campaigns and ad sets with changes inside),
  errors). The red "Showing X of Y rows ✖" clears them all.
- **Left panel:** search campaigns and ad sets (a campaign stays when one of its ad sets matches, and opens),
  order (Meta's, name, active first, newest, oldest, biggest budget, pending changes first) and show filter.

Columns, sorting and the Show/tree choices are saved in `view.json` in the data folder; column filters are not.
Each mode (Edit, Analytics) has its own columns and sort. A column filter counts only while its column shows.

## Analytics mode (GUI)

**✎ Edit | 📊 Analytics**, before the level tabs (also Ctrl+M and the View menu), switches what the window shows.
Edit mode shows and changes the settings of campaigns, ad sets and ads. Analytics mode shows what they spent and got
in a period, read from Meta (only read: nothing is changed there). Each tab keeps its own mode and period, and a
"This view" favorite keeps them too.

- **Period:** 📅 at the start of the second line above the rows. Ads Manager's presets (today, yesterday, last 3, 7,
  14, 28, 30 and 90 days, this and last week, this and last month, this year, maximum), each listed with its days, or
  chosen days on a calendar (click the first day, then the last). The days are the ad account's (its time zone), and
  "last N days" leave today out, as in Ads Manager. Next to it: when Meta gave the numbers ("as of 14:32"),
  **⟳ Refresh numbers** (F5) to read them again, or why they could not be read. It reads only the numbers: campaigns,
  ad sets and ads made or changed in Ads Manager come with **⬇ Download** in the toolbar, which in Analytics mode
  reads the numbers again too, so it is never the wrong button for the latest from Meta.
- **The table** shows the numbers right after the name and the on/off switch: Amount spent, Results (with what they
  count: "59 Purchases", "12 leadQuiz", "0 Website leads"), Cost per result, Impressions, Reach, Frequency, CPM, Link
  clicks, CTR (link) and CPC (link), then Delivery and Budget. ⚙ Columns adds clicks (all), landing page views and
  their cost, leads and cost per lead, checkouts initiated, purchases, cost per purchase, purchase value, ROAS,
  3-second video plays, hook rate (3-second plays per impression), ThruPlays, post engagements, conversations started
  and, on ads, Meta's quality, engagement rate and conversion rate rankings; any setting can sit beside them. Numbers
  line up at the right. Analytics mode starts sorted by amount spent, biggest first. Sorting, column filters
  (`>100`, `<20`…), selecting, the status switch, Activate/Pause and Budget work as in Edit mode; making something
  new (➕ New, Duplicate, Paste) or F2 goes to Edit mode, where its settings are.
- **Totals** under each number's title: of the rows shown, or of the selected rows when two or more are selected
  ("Σ 3 selected"). Rates are worked out from the sums (CTR = clicks ÷ impressions, cost per result = spent ÷
  results). Reach is not added up (a person reached by two rows would count twice), and neither are results that
  count different things (purchases and leads): those show "—".
- **Rows that did not deliver** in the period are left out once the numbers are read (View ▾ → "Only items with
  delivery in the period"); the red "Showing X of Y rows ✖" says so, and a click shows them all.
- **Properties** shows the numbers of the row in focus, or of the whole account when no row is: amount spent, results
  and cost per result; a bar per day (per week beyond three months, per month for Maximum) of the number picked
  above the chart (amount spent, results, cost per result, impressions, reach, link clicks, CTR, CPC, CPM, leads,
  purchases or purchase value), where pointing at a bar gives its day and value; then delivery, link clicks,
  conversions, video and (ads) rankings, groups with nothing in them left out; and the same days as a table ("Day by
  day"). "✎ Edit settings" goes to Edit mode on the same item.

**What the numbers are:** Meta's own, as Ads Manager shows them.
- Results and cost per result are Ads Manager's: the event each ad set optimizes for, counted with its attribution
  setting (`use_unified_attribution_setting=true`). For reach, the cost is per 1,000 people. A cost with nothing to
  divide by (spent, no results) shows "—" and sorts as the most expensive.
- Purchases are Meta's `purchase` action only. `omni_purchase` and the pixel's `offsite_conversion.fb_pixel_purchase`
  count the same sales and are never added to it. Purchase value and ROAS come from the same `purchase`. These are
  what Meta attributes to the ads, not a checkout's own sales.
- Leads are Meta's `lead` (its forms and the website's together). Amount spent is without taxes, as in Ads Manager.

**How they are read:** `act_<id>/insights` once per level (`level=campaign|adset|ad|account`, filtered to what had
impressions), and `/{item}/insights?time_increment=1` for the day by day. Opening the mode reads the level shown and
the account's total; the first time a period is read, the other levels too while the account is under half of
Meta's API limit, so switching to them is then instant. From 75% of the limit nothing is read by itself (the
account's other tools count too, and at 100% Meta locks them all out for a while): "Paused at 80% of Meta's API
limit", and ⟳ Refresh numbers reads anyway. **Numbers are not read again by themselves**: only what has no numbers
for the days shown is read (a new period; a preset whose days moved on, as "last 7 days" every day, while "last
week" stays the same all week; a level or a row never read). When Meta has newer numbers by then (15 minutes for a
period that includes today, an hour for one that ended yesterday), "as of 14:32" turns amber: ⟳ Refresh numbers
(F5) reads what is shown at once, and the other levels and rows as they are shown. ⬇ Download in Analytics mode
does the same when it ends, without forcing: numbers read since it began stay, and from 75% of the limit they wait
for ⟳. Picking periods one after another reads only the one stopped at (600 ms), as moving through the rows with
the arrows reads the day by day only of the row stopped at; the day by day is read only while Properties is open. A
field an older API version refuses (#100 "… is not valid for fields param") is left out and its column stays empty
(⚠ next to the period names it); it is remembered for that API version, so later reads do not spend a refused call
on it. A read that fails is tried again by itself after 1, 2, 4, 8 and then every 15 minutes (15 after Meta's rate
limit; never with an expired token, until it changes). Code: `src/insights.rs` (periods, reading, totals, cells) and
`src/gui/analytics.rs` (mode switch, period picker, tiles, chart).

**Kept on this computer:** `insights\act_<id>.json` in the data folder holds the last 10 periods read (and the day by
day of 40 items per period), so numbers read once show offline, with their "as of" time. It is only a copy of what
Meta has: it can be deleted at any time. `mae stats` prints the same numbers and keeps them there too.

## Status, times and targeting (GUI)

**Status and delivery** show a colored dot before Meta's words: green is running; gray is off (paused, campaign
paused, archived); blue waits on Meta (processing, in review, preapproved); amber needs attention (with issues,
billing info needed); red is rejected or deleted. In the tables the Status switch is flat until you point at it, so
it stays inside its row; click it for the list. On a dark selection (Dark theme) the dots get a white ring.
The tree on the left shows the same dot before each campaign and ad set, painted 10 px wide (a text "●" was too
small to tell the colors apart); it keeps its color when the entry is selected, and pointing at the entry names
the status.

**Pending changes** show as a second mark at the left of each row in the table, and after the status dot in the
tree: an amber dot when the item itself changed, an amber ring when only something inside it changed (an ad set or
ad in a campaign, an ad in an ad set), green with + when it is new, red with × when it will be deleted, and red with
! when its last push or check failed. Pointing at the mark says what changed ("Changed: Daily budget"), how much is
inside ("Changes inside: 1 ad set, 2 ads") or the error. View ▾ → Show → "With pending changes" lists the rings too.

**Start, stop and end times** are shown and picked on this computer's clock: a dropdown with a calendar and the
hour, sent to Meta with this computer's offset. When the account's clock differs (another time zone), it is shown
under the field. An empty end means "runs until stopped"; an end before the start is flagged. Created, Updated and
the time columns of the tables are on this computer's clock too.

**Ad sets: Conversion, Targeting, Attribution and Frequency cap** have their own parts of Properties instead of JSON:
- **Conversion:** the pixel and the event the ad set optimizes for (Meta's `promoted_object`). The Event list has
  the standard events the campaign's objective takes (a Leads campaign refuses Purchase, #100/2446814), the custom
  events (pick one, or "Another custom event" and type its exact name, as your site or server sends it) and the
  custom conversions of that pixel (archived ones left out; a custom conversion is sent with its rule, as Meta stores
  it: without `pixel_rule` Meta refuses it, #100/1885014). "How often does the pixel receive it?" reads the pixel's
  last 7 days, and the list then shows each event's count; an event that never came in is flagged, and a custom
  conversion shows when it was last received. Meta locks the pixel and the event once an
  ad set is published (#100/3260011): **Duplicate** the ad set, pick the event in the copy, pause the old one, push.
  The table's Conversion event and Pixel columns use the same words ("leadQuiz", not "OTHER"; the pixel's name).
- **Targeting:** Advantage+ audience; places as chips (click a city or pin to change its radius, within Meta's
  17–80 km / 10–50 mi for cities) and a search of Meta's places to include or exclude; age and suggested age;
  gender; languages; custom audiences (from Audiences); detailed targeting as Ads Manager shows it ("people who
  match any of", "and also any of", "excluding") with a search of Meta's interests, behaviors, job titles…;
  placements (Advantage+ or manual, by platform and placement); devices. Everything else in the targeting is kept as
  it is and listed under "Also set"; **Edit as JSON** changes any of it in Meta's words. The searches are read-only
  calls to Meta (they need the internet) and run by themselves as you type, as Ads Manager suggests: 350 ms after
  the typing stops, from 2 letters (Enter or 🔍 Search asks at once). The previous suggestions stay while new ones
  load, an emptied box clears them, and answers are remembered for the session (per ad account), also those the
  typing went past, so typing back to a word searched before shows it at once without spending an API call; Enter on
  a search already on its way waits for its answer instead of asking again. A new city gets Ads Manager's default
  radius.
- **Attribution** (click, view and engaged-view windows) is set on new and duplicated ad sets. Meta refuses a new
  window on an ad set that exists (code 1, subcode 1504040), so there it is shown read-only.
- **Frequency cap** (impressions per person every N days): Meta offers it for ad sets optimized for Reach.

These edits were checked with `mae check` (validate only) on a real ad set: a city added from the search, an
interest added from the search and the Threads placement turned on. Meta no longer takes Messenger's sponsored
messages placement, so the editor does not offer it.

## Tabs and favorites (GUI)

**Tabs** (the strip above the toolbar)
- Each tab shows one account with its own view: level, the selection at each level (campaigns, ad sets, ads),
  search, Show, column filters and sort. Several tabs can show the same account (they share its data, so an edit
  in one appears in the others) or different accounts. "•" marks tabs whose account has pending changes.
- **➕** opens a new tab: the same account, a copy of this tab, another downloaded account, or the Accounts window.
  The Accounts window has **Open in a new tab**; unticked, the account replaces what the current tab shows. Its
  lists name each account's business portfolio (Business Manager), and the filter finds accounts by it too.
- Right-click a tab to rename, duplicate, move or close it (or close the others). Middle-click, or the × inside
  the tab, closes it.
- Keys: Ctrl+W close · Ctrl+Tab / Ctrl+Shift+Tab (or Ctrl+PageDown / Ctrl+PageUp) next / previous · Alt+1…8 go
  to a tab · Alt+9 the last one · Ctrl+N a new tab with an account. Ctrl+T is Download and Ctrl+1…3 are the
  levels (Campaigns / Ad sets / Ads): see Keyboard shortcuts.
- The tabs are saved in `session.json` in the data folder and come back when the editor starts. Only the active
  tab's account is loaded then; the others load when you switch to them. Accounts no tab shows are saved and
  dropped from memory.
- A `session.json` or `favorites.json` that cannot be read is never taken for "nothing saved". A locked file is
  retried for a moment; a broken one is kept as `session.unreadable-<time>.json` (or `favorites…`) and a new one
  starts; one that cannot even be renamed is left alone and not written until the editor restarts. The log and the
  status bar say which happened.

**Favorites bar** (under the toolbar once there is a favorite; until then its "⭐ Add to favorites" is at the end of
the tab strip. Tools → Favorites bar hides it)
- **⭐ Add to favorites → the selected campaigns / ad sets / ads:** the favorite shows only those and what is inside
  them (their ad sets, ads and creatives; at a higher level, what contains them). A banner and the tree say so, and
  "✖ show all" lifts the limit. Under a favorite with a single campaign, ➕ New ad set adds to that campaign.
- **🔖 This view:** level, campaign or ad set, Show, search, column filters and sort.
- Ctrl+D saves the selection, or the view when nothing is selected.
- Click opens a favorite in the current tab (switching account when needed); Ctrl+click or middle-click opens it in a
  new tab. Right-click: open in a new tab, replace with the current selection or filters, rename, move, delete.
- Favorites of other accounts show the account's name. They are saved in `favorites.json` in the data folder.

## Events Manager and Audiences (GUI)

Both are in the toolbar and the **Tools** menu, and each opens in its own window beside the editor (move it to
another monitor, resize it, keep it open while you work). The window's title names the account of the active tab,
and it follows when you switch tabs. Opening a tool that is already open brings its window forward, clicking an ad
set in it selects that ad set in the editor and brings the editor forward, and closing the editor closes them.
Pixels, custom conversions and audiences are downloaded with the account (and on demand with
**⟳ Refresh from Meta**), so the windows work offline.

Screen readers do not see inside these windows: eframe 0.37 turns accessibility (AccessKit) on only for the main
window.

**Events Manager**
- **Datasets (pixels):** last event, automatic advanced matching, first-party cookies, owning business.
- **Event activity:** counts per event over the last 7 days (last 24 h, a bar per day, total). They are read live
  from Meta (a few hours behind) when the pixel is shown, then kept for offline use.
- **Ad sets optimizing on the pixel**, grouped by event; a click shows the ad set in the main window.
- **Custom conversions:** what each one counts (e.g. "Purchase where product_id contains 8355393"), last event, and
  the ad sets that optimize on it. Create, rename and delete.

**Audiences**
- Custom, lookalike and saved audiences: type, size, status, and how many ad sets include or exclude each one. Sort by
  clicking a column title, filter by type, search by name or id.
- Details: what the audience collects ("Facebook Page X · engaged with the Page · 30 days", "pixel Y where url contains
  /checkout · 14 days"), the lookalike source, and the ad sets that use it. Meta answers slowly when rules are listed in
  bulk (12 s per 25 audiences in a big account), so a rule is read when you select the audience and kept afterwards.
- **Include / Exclude / Remove** puts the audience in (or takes it out of) the ad sets selected in the main window.
  That is a normal offline edit of their targeting: check and push it like any other change.
- **New audience:** website visitors (pixel, event or any page, URL filter, 1 to 180 days), lookalike (source,
  country, 1 to 10%), or customer list from a CSV. Email, phone and name columns are recognized in Portuguese or
  English; every value is normalized (phones get the country code from the account currency) and hashed with
  SHA-256 on this computer, so Meta only receives hashes.

Creating, renaming and deleting audiences and custom conversions have no draft state on Meta: they apply right away,
after a confirmation for deletes, as in Ads Manager; then only the list that changed (audiences or custom
conversions) is read again. Saved audiences are read-only through the API.

## Keyboard shortcuts (GUI)

**F1** (Help → Keyboard shortcuts) lists every key, and the menus show each one next to its entry. One table in
`src/gui/keys.rs` drives the keys, the menus, that list and the key hints in tooltips and messages, so each system
shows its own keys.

**On a Mac**, Ctrl below is Cmd (⌘), Alt is Option (⌥), and the hints say so. Three exceptions take the Control
key itself (⌃), because macOS keeps the Cmd forms for itself (⌘Tab switches apps, ⌘H and ⌥⌘H hide them):
next/previous tab is **⌃Tab / ⌃⇧Tab**, and the name menus are **⌃H, ⌃⇧H, ⌃⌥H**. The delete key (Backspace on a
Mac keyboard) deletes the selected rows too. On Windows and Linux those are the same Ctrl keys as always.

| Keys | What it does |
|---|---|
| Ctrl+O | Accounts window |
| Ctrl+N | Accounts window, opening in a new tab, with the accounts on Meta listed |
| Ctrl+T | ⬇ Download (your changes are kept) |
| Ctrl+Shift+T | The same download (it always brings pixels, conversions and audiences) |
| Ctrl+K | ✔ Check (validate only), also in ⬆ Push ▾ |
| Ctrl+P | ⬆ Push review (nothing is sent before you confirm) |
| Ctrl+I · Ctrl+Shift+I | Import CSV file · Import from text |
| Ctrl+F · Ctrl+L | Search box · clear search, column filters, Show and hiding of archived |
| Ctrl+A | Select every row shown |
| Ctrl+Shift+B | Make multiple changes: the Import from text window |
| Ctrl+Z · Ctrl+Shift+Z or Ctrl+Y | Undo · redo |
| Ctrl+Shift+R | Revert the selected rows' changes |
| Delete | Delete the selected rows (on push) |
| Ctrl+Shift+P · Ctrl+Shift+A | Pause · activate the selected rows |
| Ctrl+C · Ctrl+X · Ctrl+V | Copy · cut · paste rows (see below) |
| Ctrl+Shift+C | Copy just the names |
| Ctrl+H · Ctrl+Shift+H · Ctrl+Alt+H | Rename ▾ menu at Find · at Add suffix · at Capitalization |
| Ctrl+B | Budget ▾ menu, cursor in "Set to" (Enter applies) |
| ↑ ↓ · Home End · Page Up/Down | Row cursor (Properties follows); with Shift, select on the way |
| Alt+← · Alt+→ | Up a level · down a level (into the selected rows) |
| Ctrl+1 · Ctrl+2 · Ctrl+3 | Campaigns · Ad sets · Ads |
| F2 | Name of the selected row in Properties, text selected |
| Ctrl+M | Edit mode (settings) ↔ Analytics mode (numbers) |
| F5 | Analytics mode: read the numbers from Meta again |
| Ctrl+W · Ctrl+, | Close the tab · Settings |

Tabs and favorites have their own keys: Ctrl+Tab / Ctrl+Shift+Tab (or Ctrl+PageDown / Ctrl+PageUp) next / previous
tab, Alt+1…8 a tab, Alt+9 the last one, Ctrl+D add to favorites. They were Ctrl+T new tab, Ctrl+1…9 and
Ctrl+Shift+B (favorites bar) before 13/11/2026; those keys now download, change the level and open Make multiple
changes (new tab is in File and in ➕; the favorites bar is in Tools).

**While typing in a box**, Ctrl+A, Ctrl+Z, Ctrl+C/X/V, Delete, the arrows, Home/End and F2 work on its text; the
others (Ctrl+T, Ctrl+K, Ctrl+H…) still work. Keys match exactly: Ctrl+Shift+P never also counts as Ctrl+P (egui's
`consume_key` ignores an extra Shift or Alt). With text selected in a label (an id in Properties), Ctrl+C copies
that text. While a download or push runs, only keys that look (search, move, copy) work; while a dialog is open
(Accounts, Push, Settings, Import from text), only Save and F1.

**Undo** (`src/history.rs`): every edit (fields, texts, status, budgets, rename, duplicate, new, delete, revert,
import, paste, media, page and Instagram, audiences in ad sets) is a step; typing in one field is one step until a
2-second pause; 100 steps per account. A step keeps the account's entities as they were, which costs little because
entities share their data (copy on write). Download and push start the history over, and so does reopening the
account from disk. Library writes (audiences, conversions) are applied on Meta at once and are not undone.

**Copy and paste.** Ctrl+C puts the selected rows on the clipboard as tab-separated text with the CSV columns (a
spreadsheet pastes them as cells, and Import from text takes them back). Ctrl+V in the editor pastes copies, with
what is inside them: ad sets into the campaigns selected on the Campaigns level, ads into the selected ad sets; with
none selected, or into the item's own campaign or ad set, a "… - Copy" next to it. Copies keep the name, start
paused and are created on push. Ctrl+X then Ctrl+V moves: copies where they go, the originals deleted on push (one
paste; Ctrl+Z undoes). Ctrl+V of other rows (copied from a spreadsheet) opens Import from text with them, to look at
before importing. Import from text never puts the pasted text in a text box (thousands of rows made it slow): 📋
Paste or Ctrl+V fills it, it shows the first rows and the level it found, and Import applies them like a CSV file.

## Spreadsheet round trip

`File → Export to CSV` (or `mae export`) writes UTF-8 with BOM so Excel shows accents. On import:
- comma, semicolon (Excel pt-BR) and tab files are detected automatically; UTF-16 "Unicode text" works too;
- an **empty cell means "leave unchanged"**;
- a row with an **empty `id`** creates a new entity (`campaign_id` / `adset_id` required for ad sets / ads);
- money accepts `1.234,56` and `1,234.56`;
- the Ads file has each ad's texts and URL parameters; changing them on import changes only that ad, as in the
  editor (texts with several variations are a JSON list: `["text 1","text 2"]`).

## Tests and checks

```powershell
cargo clippy --all-targets -- -D warnings
cargo test
```

Both must pass, on every system: CI (`.github/workflows/build.yml`) runs them on Windows, macOS and Linux. One test
touches the real password store, so it only runs by hand, once per system: `cargo test --lib keychain -- --ignored`
(it writes, reads and deletes a throwaway `MAE-Keychain-Test-<pid>` entry). A Claude Code Stop hook (`.claude/settings.json`, script `.claude/hooks/rust-gate.sh`) runs them
whenever Rust files changed and does not let an agent finish while either fails. It retries when the antivirus locks
build files, and it lets go after one fix attempt that leaves the same failure (it then says so). The lints in
`Cargo.toml` add: no `unsafe`, no `dbg!`/`todo!`/`unimplemented!`, and a lint is only silenced with
`#[expect(lint, reason = "...")]`, never a bare `#[allow]`.

**Crash reports.** The GUI writes every panic, from any thread, to `crash.log` in the data folder with a backtrace,
and shows it in the Activity log at the next start (the report then moves to `crash-last.log`). A background download
or upload that dies is reported instead of leaving the window busy, and after a crashed upload the workspace is
reloaded from disk (the upload saves it after every write). If the autosave thread dies, saving continues on the
window's thread.

Unit tests cover money parsing, diffing, planning, duplication, creative forks, CSV, audience rules, customer-list
hashing, audience use in ad sets, favorite items (what is inside / contains them), favorite names and the saved
tabs, the keyboard map (exact modifiers, keys left to a text box, repeats, the F1 list), undo and redo, paste and
move, capitalization and copied rows read back, and Analytics mode's periods (presets' days, keys, staleness), rows
read as Ads Manager shows them (results and their cost, `purchase` only, reach as the result), totals, cells and the
kept copy. `tests/push_mock.rs` runs a full push against a local mock of the Graph API
(creation order, id remapping, creative fork, conflicts, `--force`, a push of some items that leaves the rest
pending) and the library download and writes, and counts the calls each costs (a new ad with its creative in one
write, creatives refreshed 50 per call, thumbnail links renewed only when expired, picked campaigns and the pages
listed in one call); `tests/mcp.rs` checks that what an agent asks again costs no calls;
`tests/insights_mock.rs` reads numbers from one (parameters sent, paging, a refused field, days without delivery).
