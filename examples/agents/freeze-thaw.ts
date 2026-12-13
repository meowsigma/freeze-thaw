// Pi extension for Linux. Publish only the current durable session; never the prompt.
import { readFileSync, mkdirSync, renameSync, unlinkSync, writeFileSync, realpathSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { join, isAbsolute, sep } from "node:path";
import { randomUUID } from "node:crypto";

export default function freezeThaw(pi: any) {
  const runtime = process.env.XDG_RUNTIME_DIR;
  if (process.platform !== "linux" || !runtime || !isAbsolute(runtime)) return;
  const dir = join(runtime, "freeze-thaw");
  const boot = readFileSync("/proc/sys/kernel/random/boot_id", "utf8").trim();
  const stat = readFileSync("/proc/self/stat", "utf8");
  const ticks = stat.slice(stat.lastIndexOf(")") + 1).trim().split(/\s+/)[19];
  const path = join(dir, `${boot}:${process.pid}:${ticks}.json`);
  const clear = () => { try { unlinkSync(path); } catch (err: any) { if (err.code !== "ENOENT") throw err; } };
  const publish = (_: unknown, ctx: any) => {
    clear();
    const id = ctx.sessionManager.getSessionId();
    const file = ctx.sessionManager.getSessionFile();
    const store = join(homedir(), ".pi/agent/sessions");
    if (!file || !file.startsWith(store + sep) || !file.endsWith(`_${id}.jsonl`)) return;
    try { if (realpathSync(file) !== file || !statSync(file).isFile()) return; }
    catch { return; } // first message not persisted yet
    mkdirSync(dir, { mode: 0o700, recursive: true });
    if (realpathSync(dir) !== dir || (statSync(dir).mode & 0o077) !== 0) return;
    const tmp = `${path}.${randomUUID()}`;
    writeFileSync(tmp, JSON.stringify({agent: "pi", id, store, file}), { mode: 0o600, flag: "wx" });
    renameSync(tmp, path);
  };
  pi.on("session_start", publish);
  pi.on("agent_end", publish);
  pi.on("session_shutdown", clear);
}
