// Browser test of the browse, auto-generate, generate-many and address-help dialogs (D-241), against a live engine.
//
//   node tests/ui/browse_dialogs.js <opencap-engine> <logix_browse_sim> [screenshot-dir]
//
// `opencap-engine` is the built engine binary (engine/target/debug/opencap-engine) and `logix_browse_sim` the testkit's
// ControlLogix simulator (`cargo build -p opencap-testkit --examples`, then engine/target/debug/examples/logix_browse_sim).
// The script starts, on loopback ports and in a temporary directory: the simulator, a second engine that serves a
// simulator device over its OPC UA server, and the engine under test with an `ab_logix` device, an `opcua_client`
// device and a `modbus_tcp` device. It drives a real Chromium through every dialog, checks what the engine saved, that
// every visible string comes from the string table (a pseudo language wraps each string of en.json in markers), and that
// there is no console error or Content-Security-Policy violation. Needs Playwright (`PW_CHANNEL=chrome` uses the
// installed Chrome instead of a downloaded Chromium). Nothing here reaches a real PLC.
"use strict";
const fs = require("fs");
const os = require("os");
const path = require("path");
const net = require("net");
const { spawn } = require("child_process");
let playwright;
try { playwright = require("playwright"); } catch (e) { playwright = require("playwright-core"); }
const { chromium } = playwright;

const [engineArg, simArg, shots] = process.argv.slice(2);
const engineBin = engineArg && path.resolve(engineArg), simBin = simArg && path.resolve(simArg);
if (!engineArg || !simArg) { console.error("usage: node browse_dialogs.js <opencap-engine> <logix_browse_sim> [screenshot-dir]"); process.exit(2); }
const problems = [];
const children = [];
let tmp = "";
const ADMIN = "t-admin", VIEWER = "t-viewer";

function check(cond, what) {
  if (!cond) throw new Error("check failed: " + what);
  console.log("ok   " + what);
}
function freePort() {
  return new Promise((resolve) => { const s = net.createServer(); s.listen(0, "127.0.0.1", () => { const p = s.address().port; s.close(() => resolve(p)); }); });
}
function spawnLogged(cmd, args, opts, name) {
  const child = spawn(cmd, args, Object.assign({ stdio: ["ignore", "pipe", "pipe"] }, opts));
  child.out = "";
  child.stdout.on("data", (d) => { child.out += d; });
  child.stderr.on("data", (d) => { child.out += d; });
  child.name = name;
  children.push(child);
  return child;
}
async function waitFor(fn, what, ms = 60000) {
  const t0 = Date.now();
  for (;;) {
    try { const v = await fn(); if (v) return v; } catch (e) { /* not yet */ }
    if (Date.now() - t0 > ms) throw new Error("timed out waiting for " + what);
    await new Promise((r) => setTimeout(r, 100));
  }
}
async function http(port, method, urlPath, token, body) {
  const resp = await fetch(`http://127.0.0.1:${port}${urlPath}`, {
    method, headers: Object.assign({ "Content-Type": "application/json" }, token ? { Authorization: "Bearer " + token } : {}),
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await resp.text();
  let json = null;
  try { json = JSON.parse(text); } catch (e) { /* not JSON */ }
  return { status: resp.status, json };
}

function nodeConfig(name, port, devices, extraYaml) {
  const dir = path.join(tmp, name);
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, "poller.yaml"),
    `instance: ui-${name}\nlog_level: WARNING\nmqtt: {host: 127.0.0.1, port: 1, client_id: ui-${name}}\nsaf: {path: ${path.join(dir, "saf.sqlite")}}\n` +
    `api:\n  bind: 127.0.0.1\n  port: ${port}\n  audit_log: ${path.join(dir, "audit.jsonl")}\n  tokens:\n    - {name: ada, role: admin, token_env: UI_ADMIN}\n    - {name: vera, role: viewer, token_env: UI_VIEWER}\n` + (extraYaml || ""));
  const dev = (id, driver, host, port, params, tags) => {
    const [channel, nm] = id.split("/");
    return { id, channel, name: nm, driver, host, port, params, scan_ms: 1000, min_scan_ms: 100, timeout_ms: 1500, retries: 0, tags };
  };
  const chans = {};
  for (const d of devices) (chans[d.id.split("/")[0]] = chans[d.id.split("/")[0]] || []).push(dev(d.id, d.driver, d.host, d.port, d.params || {}, d.tags || []));
  fs.writeFileSync(path.join(dir, "devices.json"), JSON.stringify({ version: 1, channels: Object.entries(chans).map(([n, ds]) => ({ name: n, devices: ds })) }));
  return dir;
}
function startEngine(name, dir) {
  return spawnLogged(engineBin, ["run", "--config", dir], { cwd: path.join(tmp, name), env: Object.assign({}, process.env, { UI_ADMIN: ADMIN, UI_VIEWER: VIEWER }) }, name);
}

let shooting = false;
async function shot(page, name) { if (shots && shooting) await page.screenshot({ path: path.join(shots, name + ".png") }); }
function watch(page, label) {
  page.on("console", (m) => {
    if ((m.type() === "error" || m.type() === "warning") && !/status of 4\d\d|status of 50[29]/.test(m.text())) problems.push(`${label} console ${m.type()}: ${m.text()}`);
  });
  page.on("pageerror", (e) => problems.push(`${label} pageerror: ${e.message}`));
}

// ---- every visible string comes from the table (the pseudo language of tests/ui/browser_smoke.js, trimmed)
const OPEN = "⟦", CLOSE = "⟧";
async function pseudoContext(browser, en) {
  const ctx = await browser.newContext({ viewport: { width: 1360, height: 900 }, locale: "de-DE" });
  const pseudo = {};
  for (const [k, v] of Object.entries(en)) pseudo[k] = OPEN + v + CLOSE;
  const json = (b) => (route) => route.fulfill({ contentType: "application/json", body: JSON.stringify(b) });
  await ctx.route("**/ui/i18n/languages.json", json({ en: "English", de: "Pseudo" }));
  await ctx.route("**/ui/i18n/de.json", json(pseudo));
  return ctx;
}
async function untranslated(page, scope, data) {
  const found = await page.evaluate(([sel, open, close]) => {
    const root = document.querySelector(sel), out = [];
    const shown = (el) => el.checkVisibility({ visibilityProperty: true });
    const outside = (text) => { let d = 0, rest = ""; for (const ch of text) { if (ch === open) d += 1; else if (ch === close) d = Math.max(0, d - 1); else if (d === 0) rest += ch; } return rest; };
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    for (let n = walker.nextNode(); n; n = walker.nextNode()) {
      const el = n.parentElement;
      if (!el || el.closest("script, style, template, option") || !shown(el)) continue;
      const rest = outside(n.data);
      if (/[A-Za-z]{2}/.test(rest)) out.push(rest.trim());
    }
    for (const el of root.querySelectorAll("*")) {
      if (!shown(el)) continue;
      for (const a of ["placeholder", "title", "aria-label"]) { const v = el.getAttribute(a); if (v && /[A-Za-z]{2}/.test(outside(v))) out.push(outside(v).trim()); }
    }
    return out;
  }, [scope, OPEN, CLOSE]);
  const known = [...data].filter((s) => /[A-Za-z]{2}/.test(s)).sort((a, b) => b.length - a.length);
  return found.filter((text) => { let rest = text; for (const s of known) if (rest.includes(s)) rest = rest.split(s).join(" "); return /[A-Za-z]{2}/.test(rest.replace(/[A-Za-z_]+…/g, " ")); });
}
async function collectData(page) {
  const data = new Set(["opencap"]);
  const add = (v) => {
    if (typeof v === "string") { data.add(v); v.split(/[/.\[\],;= ]+/).forEach((p) => data.add(p)); }
    else if (Array.isArray(v)) v.forEach(add);
    else if (v && typeof v === "object") for (const [k, x] of Object.entries(v)) { add(k); add(x); }
  };
  await page.route("**/api/v1/**", async (route) => {
    const resp = await route.fetch();
    try { add(JSON.parse(await resp.text())); } catch (e) { /* not JSON */ }
    await route.fulfill({ response: resp });
  });
  return data;
}

async function scenario(pseudo) {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), "opencap-ui-"));
  shooting = !pseudo;
  console.log(pseudo ? "-- pseudo language: every string comes from the table" : "-- English: the flow, with screenshots");
  if (shots) fs.mkdirSync(shots, { recursive: true });
  // ---- the world: a Logix simulator, an OPC UA server, the engine under test
  const sim = spawnLogged(simBin, [], {}, "logix");
  const logixPort = parseInt((await waitFor(() => /listening on 127\.0\.0\.1:(\d+)/.exec(sim.out), "the Logix simulator"))[1], 10);
  const uaApi = await freePort(), uaPort = await freePort();
  const uaDir = nodeConfig("ua", uaApi, [{ id: "Site/PLC", driver: "simulator", host: "sim", port: 0, tags: [
    { name: "Pump.Speed", address: "SINE(60000,0,3000)", dtype: "float32" }, { name: "Pump.Running", address: "SQUARE(4000,0,1)", dtype: "bool" },
    { name: "Pump.Starts", address: "COUNTER", dtype: "int32" }, { name: "Tank.Level", address: "RAMP(30000,0,100)", dtype: "float64" },
    { name: "Tank.Name", address: "K1", dtype: "string" }] }],
    `opcua_server:\n  enabled: true\n  endpoint: opc.tcp://127.0.0.1:${uaPort}/opencap\n  anonymous: true\n  update_ms: 100\n  pki_dir: ${path.join(tmp, "ua-pki")}\n`);
  startEngine("ua", uaDir);
  await waitFor(async () => (await http(uaApi, "GET", "/health/ready")).status === 200, "the OPC UA engine");
  await waitFor(() => new Promise((res) => { const s = net.connect(uaPort, "127.0.0.1", () => { s.destroy(); res(true); }); s.on("error", () => res(false)); }), "the OPC UA port");

  const port = await freePort();
  const dir = nodeConfig("main", port, [
    { id: "Plant/CLX", driver: "ab_logix", host: "127.0.0.1", port: logixPort, tags: [{ name: "Existing", address: "SP", dtype: "int32" }] },
    { id: "Plant/UA", driver: "opcua_client", host: "127.0.0.1", port: uaPort, params: { endpoint: `opc.tcp://127.0.0.1:${uaPort}/opencap`, pki_dir: path.join(tmp, "client-pki") } },
    { id: "Plant/MB", driver: "modbus_tcp", host: "192.0.2.10", port: 502 },
  ]);
  startEngine("main", dir);
  await waitFor(async () => (await http(port, "GET", "/health")).status === 200, "the engine under test");
  const base = `http://127.0.0.1:${port}`;
  const tagCount = async (id) => ((await http(port, "GET", `/api/v1/devices/${id}/tags`, ADMIN)).json.tags || []).length;

  if (process.env.HOLD) { console.log(`holding: engine under test on ${port} (tokens ${ADMIN}/${VIEWER}), OPC UA on ${uaPort}`); await new Promise(() => {}); }
  const launch = { headless: true };
  if (process.env.PW_CHANNEL) launch.channel = process.env.PW_CHANNEL;
  const browser = await chromium.launch(launch);
  const en = JSON.parse(fs.readFileSync(path.join(__dirname, "../../engine/ui/i18n/en.json"), "utf8"));
  const ctx = pseudo ? await pseudoContext(browser, en) : await browser.newContext({ viewport: { width: 1360, height: 900 } });
  const page = await ctx.newPage();
  watch(page, "ui");
  const data = await collectData(page);
  const translated = async (scope, what) => {
    if (!pseudo) return;
    const left = await untranslated(page, scope, data);
    if (left.length) console.log(left.map((t) => `  "${t}"`).join("\n"));
    check(left.length === 0, "every visible string comes from the table: " + what);
  };

  await page.goto(base + "/ui/");
  await page.waitForSelector("#view-login");
  await page.fill("#view-login input[name=token]", ADMIN);
  await page.click("#view-login button[type=submit]");
  await page.waitForSelector("#view-dashboard, #view-tree", { state: "attached" });
  await waitFor(async () => !page.url().includes("login"), "the login to finish", 15000);

  // ================================================================ browse a Logix controller (UI-09)
  await page.goto(base + "/ui/#/tree/dev/Plant/CLX");
  await page.waitForSelector("button[name=browse-tags]:not([disabled])");
  await shot(page, "01-device-pane-buttons");
  await page.click("button[name=browse-tags]");
  await page.waitForSelector("#ws-brdlg .br-row");
  check((await page.locator("#ws-brdlg .br-row").count()) >= 7, "the controller's top level is listed (programs, tags, arrays)");
  check(await page.locator('#ws-brdlg .br-row[data-id="Program:Main"]').count() === 1, "the program folder is listed");
  check((await page.locator('#ws-brdlg .br-row[data-id="SP"] .st-duplicate').count()) === 1, "a tag the project already has is marked");
  await translated("#ws-brdlg", "browse dialog, root");
  await shot(page, "02-browse-root");
  await page.click('#ws-brdlg .br-row[data-id="Program:Main"] .br-chev');
  await page.waitForSelector('#ws-brdlg .br-row[data-id="Program:Main.Count"]');
  await page.click('#ws-brdlg .br-row[data-id="Levels"] .br-chev');
  await page.waitForSelector('#ws-brdlg .br-row[data-id="Levels[3]"]');
  await page.click('#ws-brdlg .br-row[data-id="Program:Main"] .br-chk');          // the whole program
  await page.click('#ws-brdlg .br-row[data-id="Levels[0]"] .br-chk');
  await page.click('#ws-brdlg .br-row[data-id="Levels[2]"] .br-chk');
  await page.click('#ws-brdlg .br-row[data-id="Flow"] .br-chk');
  check((await page.locator("#ws-brdlg .br-bar .small.muted, #ws-brdlg .br-bar span.muted").first().innerText()).includes("6"), "six tags are selected (three of the program, two elements, Flow)");
  await shot(page, "03-browse-tree-selected");
  await page.click("button[name=browse-add]");
  await page.waitForSelector("#browse-review tbody tr");
  check((await page.locator("#browse-review tbody tr").count()) === 6, "the review lists the six tags");
  const names = await page.locator('#browse-review input[type=text]').evaluateAll((els) => els.map((e) => e.value));
  check(names.includes("Main.Count") && names.includes("Levels[2]") && names.includes("Flow"), "names follow the tree: " + names.join(", "));
  await translated("#ws-brdlg", "browse dialog, review");
  await shot(page, "04-browse-review");
  await page.click("button[name=browse-apply]");
  await page.waitForSelector("#ws-brdlg", { state: "hidden" });
  check((await tagCount("Plant/CLX")) === 7, "the engine saved the six tags next to the existing one");
  const audit = fs.readFileSync(path.join(tmp, "main", "audit.jsonl"), "utf8");
  check(audit.includes("tag.generate"), "the change is in the audit log");

  // ================================================================ auto-generate (DEV-12)
  await page.click("button[name=auto-generate]");
  await page.waitForSelector("#browse-review tbody tr");
  await translated("#ws-brdlg", "auto-generate dialog");
  await shot(page, "05-auto-generate-review");
  const total = await page.locator("#browse-review tbody tr").count();
  check(total >= 6, `auto-generate proposes the tags the project lacks (${total})`);
  await page.click("button[name=browse-apply]");
  await page.waitForSelector("#ws-brdlg", { state: "hidden" });
  const after = await tagCount("Plant/CLX");
  check(after === 7 + total, `auto-generate added them (${after})`);

  // ================================================================ browse an OPC UA server
  await page.goto(base + "/ui/#/tree/dev/Plant/UA");
  await page.waitForSelector("button[name=browse-tags]:not([disabled])");
  await page.click("button[name=browse-tags]");
  await page.waitForSelector("#ws-brdlg .br-row");
  await shot(page, "06-browse-opcua-root");
  for (const id of ["ns=2;s=Site", "ns=2;s=Site.PLC", "ns=2;s=Site.PLC.Pump", "ns=2;s=Site.PLC.Tank"]) {
    await page.click(`#ws-brdlg .br-row[data-id="${id}"] .br-chev`);
    await page.waitForSelector(`#ws-brdlg .br-row[data-parent-of="${id}"], #ws-brdlg .br-row[data-id^="${id}."]`);
  }
  await page.waitForSelector('#ws-brdlg .br-row[data-id="ns=2;s=Site.PLC.Pump.Speed"]');
  await translated("#ws-brdlg", "browse dialog, OPC UA");
  await shot(page, "07-browse-opcua-tree");
  await page.click('#ws-brdlg .br-row[data-id="ns=2;s=Site.PLC.Pump.Speed"] .br-chk');
  await page.click('#ws-brdlg .br-row[data-id="ns=2;s=Site.PLC.Pump.Starts"] .br-chk');
  await page.click("button[name=browse-add]");
  await page.waitForSelector("#browse-review tbody tr");
  await shot(page, "08-browse-opcua-review");
  await page.click("button[name=browse-apply]");
  await page.waitForSelector("#ws-brdlg", { state: "hidden" });
  check((await tagCount("Plant/UA")) === 2, "two OPC UA tags were saved with their NodeIds");
  const uaTags = (await http(port, "GET", "/api/v1/devices/Plant/UA/tags", ADMIN)).json.tags;
  check(uaTags.every((t) => t.address.startsWith("ns=")), "their addresses are NodeIds: " + uaTags.map((t) => t.address).join(", "));

  // ================================================================ a protocol with no browse service (Modbus)
  await page.goto(base + "/ui/#/tree/dev/Plant/MB");
  await page.waitForSelector("button[name=generate-many]");
  await waitFor(async () => (await page.locator("button[name=browse-tags]").getAttribute("title")) !== "", "the reason Modbus cannot browse", 10000);
  check(await page.locator("button[name=browse-tags]").isDisabled(), "Browse tags is disabled for a Modbus device");
  await shot(page, "09-modbus-no-browse");

  // ================================================================ generate many tags (UI-10)
  await page.click("button[name=generate-many]");
  await page.waitForSelector("#ws-gndlg");
  await page.fill("input[name=gen-name]", "Reg{n}");
  await page.fill("input[name=gen-group]", "Holding");
  await page.selectOption("select[name=gen-dtype]", "uint16");
  await page.fill("input[name=gen-from-1]", "400001");
  await page.fill("input[name=gen-to-1]", "400006");
  await page.click("button[name=gen-preview]");
  await page.waitForSelector("#gen-preview tbody tr");
  check((await page.locator("#gen-preview tbody tr").count()) === 6, "the preview lists six tags");
  check((await page.locator("#gen-preview .st-new").count()) === 6, "all six are valid");
  await translated("#ws-gndlg", "generate dialog");
  await shot(page, "10-generate-preview");
  await page.fill("input[name=gen-text-0]", "x");             // an address the driver cannot read
  await page.click("button[name=gen-preview]");
  await page.waitForSelector("#gen-preview .st-invalid");
  check((await page.locator("#gen-preview .st-invalid").count()) === 6, "a bad address is marked invalid with the driver's reason");
  await shot(page, "11-generate-invalid");
  await page.fill("input[name=gen-text-0]", "");
  await page.click("button[name=gen-preview]");
  await page.waitForSelector("#gen-preview .st-new");
  await page.click("button[name=gen-apply]");
  await page.waitForSelector("#ws-gndlg", { state: "hidden" });
  check((await tagCount("Plant/MB")) === 6, "the six generated tags are saved");
  const gen = (await http(port, "GET", "/api/v1/devices/Plant/MB/tags", ADMIN)).json.tags;
  check(gen[0].name === "Holding.Reg1" && gen[0].address === "400001" && gen[5].address === "400006", "names and addresses follow the pattern");

  // ================================================================ address help (UI-07)
  await page.keyboard.press("Escape");
  await page.click("body", { position: { x: 5, y: 5 } });
  await page.evaluate(() => { location.hash = "#/tree/dev/Plant/MB"; });
  await page.click("button[name=generate-many]");
  await page.click("button[name=gen-help]");
  await page.waitForSelector("#ws-ahdlg");
  await page.fill("input[name=help-address]", "400001");
  await page.click("button[name=help-check]");
  await page.waitForSelector("#ws-ahdlg p.ok");
  await translated("#ws-ahdlg", "address help");
  await shot(page, "12-address-help-ok");
  await page.fill("input[name=help-address]", "not an address");
  await page.click("button[name=help-check]");
  await page.waitForSelector("#ws-ahdlg p.error");
  check((await page.locator("#ws-ahdlg p.error").innerText()).length > 10, "a bad address says why");
  await shot(page, "13-address-help-bad");

  await browser.close();
  check(problems.length === 0, "no console error, no CSP violation" + (problems.length ? ": " + problems.join(" | ") : ""));
  for (const c of children.splice(0)) { try { c.kill("SIGKILL"); } catch (e) { /* gone */ } }
  try { fs.rmSync(tmp, { recursive: true, force: true }); } catch (e) { /* busy */ }
}

async function main() { await scenario(false); await scenario(true); }

main().then(() => { console.log("done"); cleanup(0); }, (e) => { console.error(e); for (const c of children) console.error(`--- ${c.name}\n${c.out.slice(-1500)}`); cleanup(1); });
function cleanup(code) {
  for (const c of children) { try { c.kill("SIGKILL"); } catch (e) { /* gone */ } }
  try { fs.rmSync(tmp, { recursive: true, force: true }); } catch (e) { /* busy */ }
  process.exit(code);
}
