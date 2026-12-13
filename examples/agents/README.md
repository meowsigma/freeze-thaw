# Optional Linux terminal integrations

Freeze & Thaw does not install hooks, modify shell configuration or read chat messages.
When there is no verified identity, a Foot terminal can reopen at its directory only.
Look at `verification` in `last-thaw.json`, not just the count of reopened windows.

- **Hermes**: a single CLI/TUI ownership entry under the profile's `runtime/active_sessions.json`
  must match the foreground process and kernel creation time. The exact session must
  also exist in that profile's `state.db`. Hosted, detached or ambiguous sessions may not qualify.
- **AGY / AGYAPI**: launch as `FT_AGY_MODE=agy agy` or `FT_AGY_MODE=agyapi agyapi`;
  the latter requires your own `agyapi` command or interactive Bash function that
  exports the marker to its child, forwards arguments, and selects your API provider.
  This marker distinguishes launch modes; it does not authenticate the provider.
  A matching held presence lock and conversation database are also required.
- **Pi**: load `freeze-thaw.ts` as a trusted Pi extension (for example, in
  `~/.pi/agent/extensions/`). The first message must be persisted. Only regular
  session files in the default store qualify. Session change and shutdown clear the old receipt.
- **Maki**: no automatic publisher is included for stock Maki. An integration must
  publish the exact persisted ID and file, and its CLI must support `maki --resume ID`.
  A bare `maki` from an old snapshot is not a recoverable conversation identifier.

Receipt protocol for app developers: atomically rename a private 0600 JSON file to
`$XDG_RUNTIME_DIR/freeze-thaw/BOOT:PID:TICKS.json` (directory 0700). Use the current
agent's Linux boot ID, PID and `/proc/self/stat` field 22. Clear it before changing
sessions and on shutdown. Publish only after successful attachment and persistence.
For Maki the fields are `agent` (`maki`), `id`, `store` (absolute XDG state directory
plus `/maki`) and `file` (absolute canonical path under that store). A publisher is
trusted to supply the correct ID; never synthesize it from the newest file, command line,
or terminal title. The session marker in a freeze is data, not executable shell text.
