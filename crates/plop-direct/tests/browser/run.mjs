// Tries the crate against real browsers in a container, in both directions:
//   node crates/plop-direct/tests/browser/run.mjs <folder with playwright's node_modules> [MiB]
// Needs Docker, and `cargo build --release -p plop-direct --example peer` before it. The crate uses
// the loopback address only.
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const IMAGE = "mcr.microsoft.com/playwright:v1.66.1-noble";
const [modules, size = "64"] = process.argv.slice(2);
if (!modules) throw new Error("Name the folder that has playwright in its node_modules.");
const here = fileURLToPath(new URL(".", import.meta.url));
const peer = fileURLToPath(new URL("../../../../target/release/examples/peer", import.meta.url));

function start(program, args, name) {
  const child = spawn(program, args, { stdio: ["pipe", "pipe", "inherit"], windowsHide: true });
  child.stdin.on("error", () => {});
  return { child, name, over: new Promise((resolve) => child.on("close", resolve)) };
}

function pass(from, to) {
  createInterface({ input: from.child.stdout }).on("line", (line) => {
    if (line.includes('"kind"')) to.child.stdin.write(`${line}\n`);
    else console.log(`${from.name}: ${line}`);
  });
}

let failed = false;
for (const browser of ["chromium", "webkit"]) {
  for (const does of ["send", "receive"]) {
    const container = `plop-test-direct-${browser}-${does}-${process.pid}`;
    const seed = `${process.pid}`;
    const page = start(
      "docker",
      ["run", "--rm", "-i", "--init", "--name", container, "--shm-size=1g", "--add-host", "host.docker.internal:host-gateway",
        "-v", `${here}:/test:ro`, "-v", `${modules}:/modules/node_modules:ro`, IMAGE,
        "timeout", "120", "node", "/test/page.mjs", browser, does, size, seed],
      browser,
    );
    const app = start(peer, [does === "send" ? "receive" : "send", size, seed], "crate");
    pass(page, app);
    pass(app, page);
    const [shown, exit] = await Promise.all([page.over, app.over]);
    const right = shown === 0 && exit === 0;
    failed ||= !right;
    console.log(`${right ? "ok" : "FAILED"}: ${browser} ${does}s`);
  }
}
process.exit(failed ? 1 : 0);
