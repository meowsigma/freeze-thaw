# Optional Linux terminal integrations

Freeze & Thaw does not install hooks, modify shell configuration or read chat messages.
When there is no verified identity, a Foot terminal can reopen at its directory only.
Look at `verification` in `last-thaw.json`, not just the count of reopened windows.

Run `freeze-thaw freeze --check-agents` to inspect scoped Foot terminals without
saving a freeze. No conversation IDs or prompts appear in this check. A verified
capture identifies the persisted session; thaw independently checks attachment.

- **Hermes**: the foreground Node TUI publishes the current ID in a private
  per-process file. Freeze rereads it across the database check to catch switches.
  For other frontends, a single CLI/TUI ownership entry under the profile's `runtime/active_sessions.json`
  must match the foreground process and kernel creation time. The exact session must
  also exist in that profile's `state.db`. Hosted, detached or ambiguous sessions may not qualify.
- **AGY / AGYAPI**: launch as `FT_AGY_MODE=agy agy` or `FT_AGY_MODE=agyapi agyapi`;
  the latter requires your own `agyapi` command or interactive Bash function that
  exports the marker to its child, forwards arguments, and selects your API provider.
  This marker distinguishes launch modes; it does not authenticate the provider.
  A matching held presence lock and conversation database are also required.
  If only your `agyapi` wrapper sets `GEMINI_API_KEY`, you can opt into automatic
  detection by putting `gemini-key-wrapper` in `~/.config/freeze-thaw/agy-mode`.
  Explicit markers take priority. Do not enable this if the key is exported globally.
  Older resume strings require a verified live binding or explicit selection:
  `FT_LEGACY_RESUME=agyapi:UUID,hermes:ID freeze-thaw thaw --dry-run`.
  Use the same selection for thaw only after checking the preview. Use `agy:`
  for ordinary AGY; legacy Hermes uses the default profile. No latest-session guesses.
- **Pi**: load `freeze-thaw.ts` as a trusted Pi extension (for example, in
  `~/.pi/agent/extensions/`). The first message must be persisted. Only regular
  session files in the default store qualify. Session change and shutdown clear the old receipt.
- **Maki**: checks for exactly one write lock held by the foreground Maki process
  under `sessions/locks/ID`, and a matching `sessions/ID.jsonl` header (Base58 or UUID) in the
  same XDG state store. Multiple claims, missing headers and legacy layouts are
  not guessed. A bare command in an older snapshot cannot identify the session.
  See [Maki storage](https://github.com/tontinton/maki/blob/main/maki-storage/src/sessions.rs).

Receipt protocol for app developers: atomically rename a private 0600 JSON file to
`$XDG_RUNTIME_DIR/freeze-thaw/BOOT:PID:TICKS.json` (directory 0700). Use the current
agent's Linux boot ID, PID and `/proc/self/stat` field 22. Clear it before changing
sessions and on shutdown. Publish only after successful attachment and persistence.
For Pi, see the included extension for the fields and paths. A publisher is
trusted to supply the correct ID; never synthesize it from the newest file, command line,
or terminal title. The session marker in a freeze is data, not executable shell text.
