# kantutani

A small Rust CLI for driving Codex, Claude Code and Antigravity in persistent native terminals. Humans and automated clients share the same process, working directory and conversation. [Herdr Core](https://github.com/herdrdev/herdr-core) owns the PTYs, screen, scrollback and OSC 7501 status. Each invocation of `kantutani` uses JSON-RPC over `hc connect` and exits. No additional daemon, TCP listener, ACP adapter or HTTP service is required.

## Get started

Install [Herdr Core](https://github.com/herdrdev/herdr-core#install) and an agent CLI you already use. This version targets macOS and Linux and was tested with Core **0.1.23**, protocol generation 1.

```sh
hc --version
cargo install --locked --path .
kantutani agents
kantutani start codex --interactive --name work --cwd .
kantutani attach work
```

Press **Ctrl+\\** to detach. The agent stays alive. Run `kantutani attach work` again to return to the same terminal.

`--interactive` leaves input to the native TUI. It adds no kantutani hooks and leaves the agent's own settings, hooks and approval prompts alone. You can still use `status`, `read`, `cancel` and `stop`. New managed prompts are rejected before submission.

After the process exits, run `kantutani resume work` and then `kantutani attach work`. A saved ID reopens that conversation directly. Without one, interactive Codex opens `codex resume` and interactive Antigravity opens its `/resume` picker in the session's working directory. Choose the conversation to continue. Claude Code gets an explicit ID at launch.

Use `kantutani resume --interactive NAME` to switch an ended session to interactive mode. The choice persists across later resumes. A running terminal keeps its original settings.

## Managed prompts

Start without `--interactive` for automation. Keep the binary at a stable path because hook commands reference it.

```sh
kantutani start codex --name review --cwd .
kantutani attach review
```

Check the native login, workspace trust and hook review screens. Inspect the hooks before trusting them. Press **Ctrl+\\** to detach when ready. The agent stays alive.

```sh
kantutani prompt review "Explain the tests for this project"
kantutani status review
kantutani read review --lines 0
kantutani attach review --observe
```

The `prompt` command returns one JSON object, including the local request UUID, vendor turn ID when available, phase and final text. `read` returns terminal text, which may include other turns, UI and sensitive data.

```sh
kantutani start claude --name docs --model sonnet
kantutani prompt docs "Summarize the README" --no-wait
kantutani wait docs --timeout 300
kantutani list
kantutani cancel docs       # only while working
kantutani stop docs         # end this terminal
kantutani resume docs       # reopen the exact saved vendor session
```

To send a multiline task or keep it out of the process arguments, pipe text to `kantutani prompt review -`. Use the interactive TUI for slash commands, file pickers, approvals and mid-turn steering.

## Native integrations for managed prompts

| CLI | Session and answer |
| --- | --- |
| Codex (`cdx`) | Starts with `--no-daemon` and per-process hook configuration. Trust review is preserved. The first SessionStart may arrive only after the first prompt. Matches `turn_id` and captures Stop text. |
| Claude Code (`cc`) | Supplies an explicit session UUID and inline `--settings` hooks. Matches `prompt_id`, captures Stop text and handles StopFailure. |
| Antigravity (`agy`) | Uses `--no-server` and native hooks configured below. Correlates the top-level conversation and last input. A fully idle NO_TOOL_CALL Stop reports the transcript path and a null answer. The hook has no per-turn ID or final text field. |

For Antigravity, run `kantutani agy-hooks` and merge the printed entry into the workspace's `.agents/hooks.json` or `~/.gemini/config/hooks.json` before launch. Preserve other entries. Verify the loaded commands with `/hooks`. No config files are edited for you. Without hooks, a submitted task can execute but completion cannot be confirmed.

```sh
kantutani agy-hooks
kantutani start agy --name search
kantutani attach search
```

The native CLIs retain their own permissions and authentication. Use `start --bin /absolute/path` for nonstandard installations and repeat `--env VARIABLE_NAME` to forward selected environment values into the terminal. Re-provide these variables when resuming. Keep secrets out of CLI arguments. Core and the vendor can retain their own environment and logs.

## Concurrency and recovery

- Managed prompt callers wait behind the current turn. They compete for the next slot, without FIFO guarantees. Keep the caller alive until admission. Only the admitted request is persisted. `--no-wait` returns after submission.
- Pass a fresh UUID with `--request-id` for each logical operation. Reusing it with the same text joins the existing request. Reusing it with different text fails. Use `wait NAME --request-id UUID` to fetch an older result.
- `attach` reserves interactive input for the viewer until detach. `--observe` allows automation to continue. Direct `hc attach NAME` works too, but other Core clients bypass this lock. Core's draft guard still applies. Avoid competing writers. Core 0.1.23 supports conditional sends from idle but has no atomic condition for done or error.
- Claude Code can leave the last error on screen while accepting input. After a confirmed failed Claude turn on the same terminal, send a new `prompt` with a fresh request ID. Login and permission prompts still require `attach`.
- Antigravity can skip its Stop hook on Esc. Use `kantutani cancel NAME` so the CLI can verify that Core stopped the running request and the terminal advanced to idle. In that case `wait` returns `failed` with reason `interrupted`. A manual Esc alone does not confirm cancellation to kantutani.
- A successful send is not proof of completion. A matching native prompt and stop plus a new OSC turn at idle or done are required. A blocked permission question can advance the Core turn counter. If blocked, attach and handle it, then call `wait`. Answer text comes only from hooks.
- Exit 0 means the requested operation succeeded. Exit 2 from a wait with JSON on stdout means blocked or timed out. The job may still run. Other failures or uncertain outcomes return 1. Usage errors from clap return 2 on stderr.
- If an RPC disconnects, check `status` and `wait` before taking further action. No automatic resend occurs. For a lost launch reply use `recover NAME` to rebind the matching terminal. If delivery remains ambiguous, inspect the terminal before using `abandon NAME UUID` to release that request. This does not interrupt the agent.
- `resume` requires no live terminal or unresolved request. Managed sessions also require a recorded native ID. To import a known ID, use `start AGENT --name NEW --resume UUID`. Vendor history must exist. Core's shell fallback on cold start is disabled. Never send tasks to a replacement shell.

## State and trust

State lives in `$KANTUTANI_HOME`, defaulting to `$XDG_STATE_HOME/kantutani` or `~/.local/state/kantutani`. Use an absolute private directory (0700). Snapshots and archived replies (0600) include plaintext answers, prompt hashes, session IDs and launch settings. They persist after stop. Set `KANTUTANI_HC` to choose the Core executable. Keep `HC_SESSION` and `HC_SOCKET` consistent. Session names stay the same across resumes. The CLI verifies the Core identity, session name, label, terminal address and executable before sending input. Managed hooks must come from the saved Core address (`HC_TERMINAL_ID`).

Use this only with trusted local processes. Any client with Core socket access can run commands with your account. Hooks and OSC data are coordination signals, not authentication. [Core security model](https://github.com/herdrdev/herdr-core/blob/v0.1.23/docs/security.md).

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --locked
python3 tests/smoke.py target/debug/kantutani
```

The smoke suite runs a simulated native TUI in a real Core with a temporary HOME, isolated Core state and no model credentials. It covers concurrency, duplicate suppression, interactive and read-only viewers, permission waits, interruption, missing hooks, error handling, native resume, Core restart and terminal identity mismatch. CI packages the binary and checksum for Linux and macOS on x86_64 and arm64. Install Core separately.

MIT
