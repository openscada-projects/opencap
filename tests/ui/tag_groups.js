// Browser test of tag groups in the project tree (TAG-15, docs/configuration.md "Tag groups"), against a real engine with a
// simulator device only:
//   PW_CHANNEL=chrome NODE_PATH=<dir with playwright> node tests/ui/tag_groups.js <opencap-engine binary> [screenshot-dir]
// The tree shows groups from group objects and from dotted names together (an empty group too, with its description); a group's
// context menu makes a tag and a group in it, renames it (the tags and what names them follow), edits its description and
// deletes it (a group with tags asks first; one that something names is refused with the list). After a reload the renamed
// tags have values under their new names.
// Fails on any assertion, console error or Content-Security-Policy violation. No PLC, no broker, no real data.
"use strict";
let playwright;
try { playwright = require("playwright"); } catch (e) { playwright = require("playwright-core"); }
const { chromium } = playwright;
const { spawn } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");
const net = require("net");

const [engine, shots] = process.argv.slice(2);
const TOKEN = "ui-groups-admin";
const AUTH = { Authorization: "Bearer " + TOKEN };
const problems = [];

function check(cond, what) {
  if (!cond) throw new Error("check failed: " + what);
  console.log("ok   " + what);
}

function freePort() {
  return new Promise((resolve) => { const s = net.createServer().listen(0, "127.0.0.1", () => { const p = s.address().port; s.close(() => resolve(p)); }); });
}

function project() {
  const dev = {
    id: "Sim/S1", channel: "Sim", name: "S1", driver: "simulator", host: "sim", port: 0, scan_ms: 200, min_scan_ms: 200,
    publish: { sub_device_id: "SIM_S1", interval_ms: 500 },
    tags: [{ name: "Pumps.P1.Speed", address: "CONST(42)", dtype: "float32" }, { name: "Pumps.P1.Running", address: "CONST(1)", dtype: "bool" },
           { name: "Level", address: "CONST(7)", dtype: "float32" }],
    groups: [{ path: "Spare", description: "Reserved for the spare skid" }],
  };
  return {
    version: 2, revision: 1, name: "groups-ui", title: "Groups UI", channels: [{ name: "Sim", devices: [dev] }],
    derived: [{ id: "dbl", path: "Derived/Calc/Double", dtype: "float64", inputs: { s: "Sim/S1/Pumps.P1.Speed" }, expression: "s * 2" }],
  };
}

const holder = { page: null };

async function main() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "opencap-ui-groups-"));
  fs.mkdirSync(path.join(dir, "cfg"));
  fs.writeFileSync(path.join(dir, "cfg/project.json"), JSON.stringify(project()));
  const port = await freePort();
  fs.writeFileSync(path.join(dir, "cfg/node.yaml"),
    `instance: ui-groups\nmqtt: {host: 127.0.0.1, port: 1, client_id: ui}\nsaf: {path: ${dir}/saf.sqlite}\napi:\n  bind: 127.0.0.1\n  port: ${port}\n  audit_log: ${dir}/audit.jsonl\n  tokens:\n    - {name: ada, role: admin, token_env: UI_ADA}\n`);
  const child = spawn(engine, ["run", "--config", path.join(dir, "cfg")], { cwd: dir, env: { ...process.env, UI_ADA: TOKEN }, stdio: "ignore" });
  const base = `http://127.0.0.1:${port}`;
  try {
    for (let i = 0; ; i++) {
      try { const r = await fetch(base + "/health/ready"); if (r.ok) break; } catch (e) { /* not yet */ }
      if (i > 300) throw new Error("the engine did not become ready");
      await new Promise((r) => setTimeout(r, 100));
    }
    await run(base);
  } finally {
    child.kill();
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

async function shot(page, name) {
  if (shots) await page.screenshot({ path: path.join(shots, name + ".png"), fullPage: false });
}

const grp = (p) => `#tree-list li[data-key='grp:Sim/S1/${p}.']`;
const tag = (n) => `#tree-list li[data-key='tag:Sim/S1/${n}']`;
const DLG = "#ws-gdlg";

async function api(base, urlPath) {
  const r = await fetch(base + urlPath, { headers: AUTH });
  return r.json();
}

// right-click a tree row and pick an item of its context menu by its label
async function menu(page, rowSel, label) {
  await page.click(rowSel + " .tree-link", { button: "right" });
  await page.waitForSelector("#ws-ctx", { state: "visible" });
  await page.locator("#ws-ctx button:not([disabled])", { hasText: label }).first().click();
}

// Opens a tree row until its child row is there. The tree is drawn again after a reload, so "is it open?" and the
// click on its toggle can fall on either side of that redraw: a click that closed the row is followed by another.
async function expand(page, parent, child) {
  const until = Date.now() + 30000;
  while (Date.now() < until) {
    if ((await page.locator(child).count()) > 0) return;
    await page.click(parent + " .tree-toggle", { timeout: 5000 }).catch(() => {});
    try {
      await page.waitForSelector(child, { timeout: 1500 });
      return;
    } catch (_) {
      // not there: closed by the click, or drawn again in between; look again
    }
  }
  throw new Error("the row " + child + " did not appear under " + parent);
}

async function run(base) {
  const browser = await chromium.launch({ channel: process.env.PW_CHANNEL || undefined });
  const context = await browser.newContext({ viewport: { width: 1280, height: 860 } });
  const page = await context.newPage();
  holder.page = page;
  // the refused delete below answers 409 on purpose; any other console error fails the run
  page.on("console", (m) => { if ((m.type() === "error" || m.type() === "warning") && !/status of 4\d\d/.test(m.text())) problems.push(`console ${m.type()}: ${m.text()}`); });
  page.on("pageerror", (e) => problems.push(`pageerror: ${e.message}`));
  await page.goto(base + "/ui/");
  await page.waitForSelector("#view-login");
  await page.fill("#view-login input[name=token]", TOKEN);
  await page.click("#view-login button[type=submit]");
  await page.waitForSelector("#view-tree");

  // ---- the tree: groups from dotted names and from group objects together
  await page.goto(base + "/ui/#/tree/dev/Sim/S1");
  await page.waitForSelector(grp("Pumps"));
  await page.waitForSelector(grp("Spare"));
  check((await page.locator(grp("Pumps") + " .tree-hint").textContent()) === "2", "a group from dotted tag names shows with its tag count");
  check((await page.locator(grp("Spare") + " .tree-hint").textContent()) === "0", "a group object with no tags shows in the tree");
  check((await page.locator(grp("Spare") + " .tree-group").getAttribute("title")) === "Reserved for the spare skid", "the group carries its description");
  check((await page.locator(tag("Level")).count()) === 1, "a tag outside every group stays at the device level");
  await shot(page, "groups-tree");

  // ---- New Tag Group from the device's menu
  await menu(page, "#tree-list li[data-key='dev:Sim/S1']", "New Tag Group");
  await page.waitForSelector(DLG, { state: "visible" });
  check(await page.locator(DLG + " button[name=group-ok]").isDisabled(), "a group needs a name before it can be created");
  await page.fill(DLG + " input[name=group-name]", "Valves");
  await page.fill(DLG + " input[name=group-description]", "Inlet valves");
  await shot(page, "groups-new");
  await page.click(DLG + " button[name=group-ok]");
  await page.waitForSelector(DLG, { state: "hidden" });
  await page.waitForSelector(grp("Valves"));
  let got = await api(base, "/api/v1/devices/Sim/S1/groups/Valves");
  check(got.group.explicit === true && got.group.description === "Inlet valves" && got.group.total_tags === 0, "the new empty group is in the project with its description");

  // ---- a tag made from the group's menu starts with the group's name
  await menu(page, grp("Valves"), "New Tag");
  await page.waitForSelector("#ws-tdlg", { state: "visible" });
  check((await page.inputValue("#ws-tdlg input[name=tag-name]")) === "Valves.", "New Tag in a group starts the name with the group");
  await page.fill("#ws-tdlg input[name=tag-name]", "Valves.V1");
  await page.fill("#ws-tdlg input[name=tag-address]", "CONST(3)");
  await page.click("#ws-tdlg .ws-dlg-foot button.primary");
  await page.waitForSelector("#ws-tdlg", { state: "hidden" });
  await page.waitForSelector(tag("Valves.V1"));
  check((await page.locator(grp("Valves") + " .tree-hint").textContent()) === "1", "the tag is listed inside the group");

  // ---- a group in a group: the parent is filled in
  await menu(page, grp("Valves"), "New Tag Group");
  await page.waitForSelector(DLG, { state: "visible" });
  check((await page.inputValue(DLG + " input[name=group-parent]")) === "Valves", "New Tag Group in a group fills in the parent");
  await page.fill(DLG + " input[name=group-name]", "Bypass");
  await page.click(DLG + " button[name=group-ok]");
  await page.waitForSelector(DLG, { state: "hidden" });
  await page.waitForSelector(grp("Valves.Bypass"));
  check(true, "the nested empty group shows under its parent");

  // ---- a name the engine refuses is reported in the dialog
  await menu(page, "#tree-list li[data-key='dev:Sim/S1']", "New Tag Group");
  await page.waitForSelector(DLG, { state: "visible" });
  await page.fill(DLG + " input[name=group-name]", "Level");
  await page.click(DLG + " button[name=group-ok]");
  await page.waitForFunction(() => /Level/.test((document.querySelector("#ws-gdlg .error")?.textContent || "") + (document.querySelector("#ws-gd-errors")?.textContent || "")));
  check(true, "a group named like a tag is refused with the engine's reason");
  await page.click(DLG + " button[name=group-cancel]");
  await page.waitForSelector(DLG, { state: "hidden" });

  // ---- rename: the tags and what names them follow, and the dialog says what changed
  await menu(page, grp("Pumps"), "Rename or move");
  await page.waitForSelector(DLG, { state: "visible" });
  check((await page.inputValue(DLG + " input[name=group-name]")) === "Pumps", "the rename dialog starts from the current name");
  check(await page.locator(DLG + " button[name=group-ok]").isDisabled(), "nothing to rename until the name changes");
  await page.fill(DLG + " input[name=group-name]", "Motors");
  await page.click(DLG + " button[name=group-ok]");
  await page.waitForSelector("#ws-gd-notes li");
  check(/Pumps is now Motors: 2 tags renamed/.test(await page.locator(DLG + " .ws-dlg-body").textContent()), "the dialog says what was renamed");
  const notes = (await page.locator("#ws-gd-notes li").allTextContents()).join(" | ");
  check(/Sim\/S1\/Pumps\.P1\.Speed/.test(notes) && /Sim\/S1\/Motors\.P1\.Speed/.test(notes), "the dialog lists the reference that followed: " + notes);
  await shot(page, "groups-renamed");
  await page.click(DLG + " button[name=group-cancel]");
  await page.waitForSelector(DLG, { state: "hidden" });
  await page.waitForSelector(grp("Motors"));
  await page.waitForSelector(grp("Pumps"), { state: "detached" });
  const names = (await api(base, "/api/v1/devices/Sim/S1")).device.tags.map((t) => t.name).sort();
  check(JSON.stringify(names) === JSON.stringify(["Level", "Motors.P1.Running", "Motors.P1.Speed", "Valves.V1"]), "the tags of the group have their new names: " + names.join(", "));
  const derived = JSON.stringify(await api(base, "/api/v1/derived"));
  check(derived.includes("Sim/S1/Motors.P1.Speed") && !derived.includes("Pumps.P1.Speed"), "the derived tag reads the renamed tag");

  // ---- properties: the description
  await menu(page, grp("Spare"), "Properties");
  await page.waitForSelector(DLG, { state: "visible" });
  check((await page.inputValue(DLG + " input[name=group-description]")) === "Reserved for the spare skid", "Properties shows the description");
  await page.fill(DLG + " input[name=group-description]", "Spare skid, not wired yet");
  await page.click(DLG + " button[name=group-ok]");
  await page.waitForSelector(DLG, { state: "hidden" });
  await page.waitForFunction(() => document.querySelector("#tree-list li[data-key='grp:Sim/S1/Spare.'] .tree-group")?.getAttribute("title") === "Spare skid, not wired yet");
  check(true, "the edited description is saved and shown");

  // ---- delete: a group something names is refused with the list
  await menu(page, grp("Motors"), "Delete");
  await page.waitForSelector(DLG, { state: "visible" });
  check(await page.locator(DLG + " button[name=group-ok]").isDisabled(), "a group with tags is not deleted before the choice is made");
  await page.check(DLG + " input[name=group-recursive]");
  await page.click(DLG + " button[name=group-ok]");
  await page.waitForSelector("#ws-gd-errors li");
  const refused = (await page.locator("#ws-gd-errors li").allTextContents()).join(" | ");
  check(/dbl/.test(refused), "the delete is refused and names the derived tag that reads the group: " + refused);
  await shot(page, "groups-delete-refused");
  await page.click(DLG + " button[name=group-cancel]");
  await page.waitForSelector(DLG, { state: "hidden" });
  check((await page.locator(grp("Motors")).count()) === 1, "the refused group is still there");

  // ---- delete: a group with tags after the choice, and an empty one without it
  await menu(page, grp("Valves"), "Delete");
  await page.waitForSelector(DLG, { state: "visible" });
  await page.check(DLG + " input[name=group-recursive]");
  await page.click(DLG + " button[name=group-ok]");
  await page.waitForSelector(DLG, { state: "hidden" });
  await page.waitForSelector(grp("Valves"), { state: "detached" });
  got = await api(base, "/api/v1/devices/Sim/S1");
  check(!got.device.tags.some((t) => t.name.startsWith("Valves.")) && !(got.device.groups || []).some((g) => g.path.startsWith("Valves")), "the group, its tag and its sub-group are gone from the project");
  await menu(page, grp("Spare"), "Delete");
  await page.waitForSelector(DLG, { state: "visible" });
  check(!(await page.locator(DLG + " input[name=group-recursive]").isVisible()), "an empty group asks for no extra choice");
  await page.click(DLG + " button[name=group-ok]");
  await page.waitForSelector(DLG, { state: "hidden" });
  await page.waitForSelector(grp("Spare"), { state: "detached" });
  check(true, "the empty group is deleted");

  // ---- after a reload the renamed tags are polled under their new names
  const res = await fetch(base + "/api/v1/reload", { method: "POST", headers: AUTH });
  check(res.ok, "reload");
  await expand(page, grp("Motors"), grp("Motors.P1"));
  await expand(page, grp("Motors.P1"), tag("Motors.P1.Speed"));
  await page.waitForFunction(() => /42/.test(document.querySelector("#tree-list li[data-key='tag:Sim/S1/Motors.P1.Speed']")?.textContent || ""), null, { timeout: 30000 });
  check(true, "after the reload the renamed tag has its value under the new name");
  await shot(page, "groups-after-reload");

  check(problems.length === 0, "no console error or CSP violation: " + problems.join("; "));
  await browser.close();
}

main().catch(async (e) => {
  console.error(e);
  const dir = process.env.UI_TRACE_DIR || shots;
  if (dir && holder.page) { try { fs.mkdirSync(dir, { recursive: true }); await holder.page.screenshot({ path: path.join(dir, "FAILED-tag_groups.png"), timeout: 5000 }); } catch (e2) { /* page gone */ } }
  process.exit(1);
});
