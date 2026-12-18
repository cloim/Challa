import { execFile } from "node:child_process";
import { homedir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";

const exec = promisify(execFile);

export async function runUiAudit(url) {
  const audit = pathToFileURL(join(homedir(), ".agents/skills/balance-ui-ux-rules/scripts/ui-audit.mjs")).href;
  const name = JSON.stringify(`Challa UI audit ${process.pid} ${Date.now()}`);
  const args = JSON.stringify(["--url", url, "--json"]);
  const code = `const { run } = await import(${JSON.stringify(audit)}); const task = await createTaskSpace(${name}); const result = await run(${args}, task); console.log("AUDIT_EXIT_CODE=" + result.exitCode);`;
  try {
    const { stdout: out, stderr: err } = await exec("ego-browser", ["nodejs", "-e", code]);
    await exec("ego-browser", ["nodejs", "-e", `const task = await useTaskSpace(${name}); await task.finish({ keep: [] });`]);
    const exitCode = /^AUDIT_EXIT_CODE=(\d+)$/mu.exec([out, err].join("\n"));
    return { code: exitCode ? Number(exitCode[1]) : 1, out, err };
  } catch (error) {
    return { code: 1, out: error.stdout ?? "", err: error.stderr || error.message };
  }
}
