# photao

Natural-language **local photo find** (“说话找图”). Ask for a photo in plain language; confirm ranked candidates in a small TUI; open the right one in your system viewer.

The terminal half-block preview is only for **confirming candidates**, not browsing a library.

## Prerequisites

1. A local OpenAI-compatible agent/API that can search your photo paths and return JSON with image paths (the existing agentao-style stack on `:9090` works).
2. Rust stable (`edition = "2024"` needs a recent toolchain).

## Daily use

```bash
# optional: point at your agent
export PHOTAO_API=http://127.0.0.1:9090/v1

# required for preview + open (path allowlist root)
export PHOTAO_ROOT="$HOME/Pictures"

cargo run --release -- --root "$PHOTAO_ROOT"
```

Or one shot:

```bash
cargo run --release -- --api http://127.0.0.1:9090/v1 --root ~/Pictures
```

Extra readable roots (Photos Library + Downloads, etc.):

```bash
photao --root ~/Pictures --allow ~/Downloads
# or: PHOTAO_ALLOW=/other/root:/third/root
```

### Loop

1. Start your local agent so `GET $PHOTAO_API/models` and `POST …/chat/completions` (SSE) work.
2. Run photao with `--root` set to the photo tree the agent is allowed to cite.
3. Type a find query (e.g. “beach sunset last summer”) and press **Enter**.
4. When JSON candidates appear, use **↑↓** to select; the preview is only confirmation.
5. **Enter** (on Candidates / Image) or **Ctrl+O** opens the file with `open` / `xdg-open`.

### Keys

| Key | Action |
|-----|--------|
| Enter (prompt) | Send query |
| Enter / Ctrl+O (candidates) | Open selected path externally |
| Ctrl+G | Model list |
| Ctrl+N | New conversation |
| Ctrl+F | Full-screen candidate confirm |
| Tab | Cycle focus |
| Ctrl+C | Quit |

## Config

| Flag / env | Meaning | Default |
|------------|---------|---------|
| `--api` / `PHOTAO_API` | API base URL | `http://127.0.0.1:9090/v1` |
| `--root` / `PHOTAO_ROOT` | Library root (allowlist) | unset (chat works; preview/open blocked) |
| `--allow` / `PHOTAO_ALLOW` | Extra roots (`:`-separated in env) | — |
| `--model` / `PHOTAO_MODEL` | Preferred model id | server list / `general` |
| `--offline` | UI only, no network | off |

Paths returned by the model are **only** previewed or opened if they resolve under `--root` / `--allow`.

## Develop

```bash
cargo test
cargo run -- --offline --root /tmp
```

## Not in scope (yet)

Local vector DB, session persistence, and in-app photo browsing stay deferred. This crate is the daily find → confirm → open front-end for your existing agent API.
