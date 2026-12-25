// Runs in the container: a browser's end of a direct connection. The signals go in and out as lines
// of JSON, signed as the protocol says, and the other end is the crate's `peer` example.
import { createHash, createPrivateKey, createPublicKey, sign, verify } from "node:crypto";
import { lookup } from "node:dns/promises";
import { createRequire } from "node:module";
import { createInterface } from "node:readline";

const playwright = createRequire("/modules/")("playwright");
const [browserName, does, size, seed] = process.argv.slice(2);
const chunks = (Number(size) * 2 ** 20) / (4 << 20);

const sha256 = (data) => createHash("sha256").update(data).digest();
const tuple = (label, ...fields) =>
  Buffer.concat(
    [Buffer.from(label), ...fields].flatMap((field) => {
      const length = Buffer.alloc(4);
      length.writeUInt32BE(field.length);
      return [length, field];
    }),
  );
const device = (end) => {
  const secret = sha256(`${seed} ${end} signing`);
  const prefix = Buffer.from("302e020100300506032b657004220420", "hex");
  const key = createPrivateKey({ key: Buffer.concat([prefix, secret]), format: "der", type: "pkcs8" });
  const publicKey = createPublicKey(key);
  const raw = Buffer.from(publicKey.export({ format: "jwk" }).x, "base64url");
  return { key, publicKey, id: sha256(tuple("plop/v1/device-id", raw)).subarray(0, 16) };
};
const [sender, destination] = [device("sender"), device("destination")];
const session = Buffer.alloc(16, 3);
const attempt = [Buffer.alloc(16, 1), Buffer.alloc(16, 2), session, sender.id, destination.id];
const signed = (kind, ...descriptions) =>
  tuple(`plop/v1/direct-${kind}`, ...attempt, ...descriptions.map(sha256));

const [mine, theirs] = does === "send" ? [sender, destination] : [destination, sender];
const say = (kind, data, sig) =>
  console.log(JSON.stringify({ session: session.toString("base64url"), kind, data, sig: sig?.toString("base64url") }));

// The crate listens on the PC's own loopback address only, which a container reaches this way.
const pc = (await lookup("host.docker.internal", 4)).address;

const browser = await playwright[browserName].launch();
const page = await browser.newPage();
page.on("console", (message) => console.error(`page: ${message.text()}`));
let offer;
await page.exposeFunction("signal", (kind, data) => {
  if (kind === "offer") offer = data;
  const sig = { offer: () => signed("offer", data), answer: () => signed("answer", offer, data) }[kind];
  say(kind, data, sig && sign(null, sig(), mine.key));
});
const report = new Promise((resolve) => page.exposeFunction("report", resolve));

await page.evaluate(
  ({ does, chunks }) => {
    const CHUNK = 4 << 20;
    const pc = (globalThis.pc = new RTCPeerConnection());
    const early = [];
    const description = async (made) => {
      await pc.setLocalDescription(made);
      globalThis.signal(made.type, made.sdp);
    };
    pc.onicecandidate = ({ candidate }) => {
      if (candidate?.candidate) globalThis.signal("candidate", candidate.toJSON());
    };
    pc.oniceconnectionstatechange = () => console.log(pc.iceConnectionState);
    globalThis.take = async ({ kind, data }) => {
      if (kind === "candidate") {
        if (pc.remoteDescription) await pc.addIceCandidate(data);
        else early.push(data);
      }
      if (kind !== "offer" && kind !== "answer") return;
      await pc.setRemoteDescription({ type: kind, sdp: data });
      if (kind === "offer") await description(await pc.createAnswer());
      for (const candidate of early.splice(0)) await pc.addIceCandidate(candidate);
    };
    const begun = performance.now();
    const done = (problem) => {
      const seconds = (performance.now() - opened) / 1000;
      globalThis.report({
        problem,
        opened_ms: Math.round(opened - begun),
        mb_per_second: Math.round((chunks * CHUNK) / 1e6 / seconds),
      });
    };
    let opened;

    const send = async (channel) => {
      const gots = new Set();
      let heard;
      const have = new Promise((resolve) => (heard = resolve));
      let wake = () => {};
      channel.onmessage = ({ data }) => {
        const view = new DataView(data);
        if (view.getUint8(0) === 2) heard();
        if (view.getUint8(0) === 3) gots.add(view.getUint32(1));
        wake();
      };
      channel.onbufferedamountlow = () => wake();
      channel.bufferedAmountLowThreshold = 4 << 20;
      const until = async (ready) => {
        while (!ready()) await new Promise((resolve) => (wake = resolve));
      };
      await have;
      opened = performance.now();
      const PART = 65536 - 13;
      for (let chunk = 0; chunk < chunks; chunk++) {
        await until(() => chunk - gots.size < 16);
        for (let offset = 0; offset < CHUNK; offset += PART) {
          const message = new Uint8Array(13 + Math.min(PART, CHUNK - offset)).fill(chunk);
          const view = new DataView(message.buffer);
          view.setUint8(0, 1);
          [chunk, offset, CHUNK].forEach((number, at) => view.setUint32(1 + 4 * at, number));
          await until(() => channel.bufferedAmount + message.length <= 8 << 20);
          channel.send(message);
        }
      }
      await until(() => gots.size === chunks);
      channel.send(new Uint8Array([4]));
      done();
    };

    const receive = (channel) => {
      opened = performance.now();
      channel.send(new Uint8Array([2, 0, 0, 0, 0]));
      let [chunk, received] = [0, 0];
      channel.onmessage = ({ data }) => {
        const view = new DataView(data);
        if (view.getUint8(0) === 4) return done(chunk === chunks ? undefined : `only ${chunk} chunks`);
        const header = [view.getUint8(0), view.getUint32(1), view.getUint32(5), view.getUint32(9)];
        if (String(header) !== String([1, chunk, received, CHUNK])) return done(`wrong part ${header}`);
        const bytes = new Uint8Array(data, 13);
        if (bytes.some((byte) => byte !== chunk % 256)) return done(`chunk ${chunk} is damaged`);
        received += bytes.length;
        if (received < CHUNK) return;
        const got = new DataView(new ArrayBuffer(5));
        got.setUint8(0, 3);
        got.setUint32(1, chunk++);
        channel.send(got.buffer);
        received = 0;
      };
    };

    const begin = (channel, then) => {
      channel.binaryType = "arraybuffer";
      if (channel.readyState === "open") then(channel);
      else channel.onopen = () => then(channel);
    };
    if (does === "send") {
      begin(pc.createDataChannel("plop/1"), send);
      pc.createOffer().then(description);
    } else pc.ondatachannel = ({ channel }) => begin(channel, receive);
  },
  { does, chunks },
);

createInterface({ input: process.stdin }).on("line", async (line) => {
  const signal = JSON.parse(line);
  const { kind, data } = signal;
  if (kind === "offer") offer = data;
  if (kind === "offer" || kind === "answer") {
    const over = kind === "offer" ? signed("offer", data) : signed("answer", offer, data);
    if (!verify(null, over, theirs.publicKey, Buffer.from(signal.sig, "base64url")))
      throw new Error(`the ${kind}'s signature isn't valid`);
  }
  if (kind === "candidate") data.candidate = data.candidate.replace(" 127.0.0.1 ", ` ${pc} `);
  await page.evaluate((signal) => globalThis.take(signal), { kind, data });
});

const result = await report;
console.error(`${browserName} ${does}s: ${JSON.stringify(result)}`);
// What was said last still has to arrive.
await page.evaluate(() => new Promise((resolve) => {
  if (pc.connectionState !== "connected") resolve();
  pc.onconnectionstatechange = resolve;
  setTimeout(resolve, 2000);
}));
await browser.close();
process.exit(result.problem ? 1 : 0);
