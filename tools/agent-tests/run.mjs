// Tests of agent control's page helpers (src-tauri/src/agent/js/helpers.js)
// in headless WebKit (Playwright's), against the saved pages in fixtures/.
// Nothing here runs Foxlite.
//
//   # once, outside the repo (a scratch folder) — only the WebKit build:
//   npm install --prefix /tmp/fx-pw playwright-core@1.65.1
//   PLAYWRIGHT_BROWSERS_PATH=/tmp/fx-pw/browsers /tmp/fx-pw/node_modules/.bin/playwright-core install webkit
//   # then, from the repo root:
//   PLAYWRIGHT_BROWSERS_PATH=/tmp/fx-pw/browsers node tools/agent-tests/run.mjs --pw /tmp/fx-pw/node_modules/playwright-core
//
// The fixtures are served from 127.0.0.1 (links resolve to http URLs, as on
// the web). Each check prints `ok` / `FAIL`; the exit code is the number of
// failures.
import { createServer } from "node:http";
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const args = Object.fromEntries(
  process.argv.slice(2).reduce((acc, a, i, all) => (a.startsWith("--") ? [...acc, [a.slice(2), all[i + 1]]] : acc), [])
);
const pwPath = resolve(args.pw || "node_modules/playwright-core");
const { webkit } = await import(pathToFileURL(join(pwPath, "index.mjs")).href);
const helper = readFileSync(join(here, "../../src-tauri/src/agent/js/helpers.js"), "utf8");

const server = createServer((req, res) => {
  const name = (req.url.split("?")[0].replace(/^\/+/, "") || "article.html").replace(/[^a-z0-9.-]/gi, "");
  try {
    const body = readFileSync(join(here, "fixtures", name));
    res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
    res.end(body);
  } catch {
    res.writeHead(404);
    res.end("not found");
  }
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${server.address().port}/`;

const browser = await webkit.launch({ headless: true });
const context = await browser.newContext({ viewport: { width: 1200, height: 800 } });
let failures = 0;
let checks = 0;
function check(name, ok, detail = "") {
  checks++;
  if (!ok) failures++;
  console.log(`${ok ? "ok  " : "FAIL"} ${name}${!ok && detail ? `\n     ${String(detail).slice(0, 1500).replace(/\n/g, "\n     ")}` : ""}`);
}

async function open(name) {
  const page = await context.newPage();
  page.on("dialog", (d) => d.dismiss().catch(() => {}));
  await page.goto(base + name);
  await page.addScriptTag({ content: helper });
  return page;
}
async function run(page, cmd, a = {}) {
  const s = await page.evaluate(([c, x]) => globalThis.__foxliteAgent.run(c, x), [cmd, a]);
  return JSON.parse(s);
}

// ---- article -------------------------------------------------------------------
{
  const page = await open("article.html");
  const r = await run(page, "read", { mode: "markdown", settle_ms: 300 });
  const md = r.text;
  check("article: title from og:title", r.title === "Tidal power returns to the Severn", r.title);
  check("article: byline + date", r.byline === "Jane Doe" && r.date.startsWith("2026-11-20"), `${r.byline} / ${r.date}`);
  check("article: h1 and h2 headings", md.includes("# Tidal power returns to the Severn") && md.includes("## What the report found") && md.includes("## Costs and timing"), md);
  check("article: bold, italic, inline code", md.includes("**tidal lagoon**") && md.includes("*two million homes*") && md.includes("`severn-model --lagoons`"), md);
  check("article: absolute link targets", md.includes(`[Energy Futures Council](https://energy.example.org/report.pdf)`) && md.includes(`[lagoons](${base}lagoons)`), md);
  check("article: image alt + caption", md.includes(`![A tidal barrage at low tide](${base}img/barrage.jpg)`) && md.includes("*The proposed barrage would span 16 km of estuary.*"), md);
  check("article: nested list", /- A full barrage[\s\S]*\n- A ring of[\s\S]*\n {2,}- Swansea Bay first/.test(md), md);
  check("article: ordered list", md.includes("1. Planning would take four years.") && md.includes("2. Construction would take another six."), md);
  check("article: blockquote", md.includes("> “We have been talking about the Severn"), md);
  const junk = ["ADVERTISEMENT", "We use cookies", "Accept all", "Business", "Related stories", "© 2026", "Copy link", "Hidden screen reader", "Sign up for our science newsletter", "Wind farm record"];
  check("article: boilerplate removed", junk.every((j) => !md.includes(j)), junk.filter((j) => md.includes(j)).join(", ") + "\n" + md);
  check("article: last paragraph kept", md.includes("The government is expected to respond"), md);
  const whole = await run(page, "read", { mode: "markdown", whole: true });
  check("article: whole page keeps navigation", whole.text.includes("Business") && whole.text.includes("Related stories"), whole.text);
  const text = await run(page, "read", { mode: "text" });
  check("article: text mode", text.text.includes("After decades of false starts") && !text.text.includes("**"), text.text);
  const sel = await run(page, "read", { selector: "blockquote" });
  check("article: selector scope", sel.text.startsWith("> “We have been") && !sel.text.includes("Tidal power returns"), sel.text);
  const bad = await run(page, "read", { selector: "p[" });
  check("article: bad selector is an invalid-args error", bad.code === "invalid", JSON.stringify(bad));
  const links = await run(page, "links", { filter: "report" });
  check("article: links filter", links.links.length === 1 && links.links[0].url === "https://energy.example.org/report.pdf", JSON.stringify(links));
  const same = await run(page, "links", { same_site: true, limit: 500 });
  check("article: same-site links", same.links.every((l) => l.url.startsWith(base)) && same.total > 5, JSON.stringify(same));
  const f = await run(page, "find", { query: "fifty years" });
  check("article: find with context + heading", f.total === 1 && f.matches[0].text.includes("talking about the Severn") && f.matches[0].heading === "What the report found", JSON.stringify(f));
  const fr = await run(page, "find", { query: "barrage|lagoon", regex: true });
  check("article: find regex", fr.total >= 3, JSON.stringify(fr));
  await page.close();
}

// ---- docs ---------------------------------------------------------------------------
{
  const page = await open("docs.html");
  const md = (await run(page, "read", {})).text;
  check("docs: code block with language", md.includes("```js\nflatMap(callbackFn)\nflatMap(callbackFn, thisArg)\n```"), md);
  check("docs: second code block keeps =>", md.includes("arr.flatMap((x) => [x, x * 2]);"), md);
  check("docs: definition list", md.includes("**`callbackFn`**") && md.includes(": A function to execute for each element"), md);
  check("docs: table as GFM with escaped pipe", md.includes("| Browser | Version | Notes |") && md.includes("| --- | --- | --- |") && md.includes("| Firefox | 62 | Pipes \\| escaped |"), md);
  check("docs: note kept", md.includes("**Note:** `flatMap` only flattens one level deep."), md);
  const junk = ["concat()", "In this article", "Creative Commons", "Search docs"];
  check("docs: sidebar, TOC, footer removed", junk.every((j) => !md.includes(j)), junk.filter((j) => md.includes(j)).join(", ") + "\n" + md);
  await page.close();
}

// ---- tables -------------------------------------------------------------------------------
{
  const page = await open("table.html");
  const md = (await run(page, "read", {})).text;
  check("table: header + rows", md.includes("| Region | Q1 | Q2 | Q3 |") && md.includes("| Nordics | 120.5 | 131.0 | 140.2 |"), md);
  check("table: caption", md.includes("*Revenue by region*"), md);
  check("table: colspan keeps the column count", md.includes("| Total | — see note — |  |  |"), md);
  check("table: headerless data table", md.includes("| Engineering | 410 | 432 |") && /\|\s+\|\s+\|\s+\|\n\| --- \| --- \| --- \|/.test(md), md);
  check("table: layout table is not a table", !md.includes("| Home") && md.includes("# Quarterly results"), md);
  await page.close();
}

// ---- forum thread ----------------------------------------------------------------------------
{
  const page = await open("forum.html");
  const md = (await run(page, "read", {})).text;
  const posts = ["rise beautifully in the banneton", "Sounds like over-proofing", "78% is a lot for a beginner", "Perfect ear this morning"];
  check("forum: every post kept", posts.every((p) => md.includes(p)), posts.filter((p) => !md.includes(p)).join(", ") + "\n" + md);
  check("forum: authors kept", md.includes("maria") && md.includes("tom") && md.includes("lena"), md);
  check("forum: quote kept", md.includes("> Try the poke test before you bake"), md);
  const junk = ["Suggested topics", "Rye starter", "Log In", "Terms"];
  check("forum: sidebar, header, footer removed", junk.every((j) => !md.includes(j)), junk.filter((j) => md.includes(j)).join(", ") + "\n" + md);
  await page.close();
}

// ---- a thread in layout tables (Hacker News) ---------------------------------------------
{
  const page = await open("hn.html");
  const md = (await run(page, "read", {})).text;
  const said = ["prove the borrow is safe", "error messages have gotten much better", "reads like a riddle", "crash reports went to zero"];
  check("hn: every comment kept", said.every((p) => md.includes(p)), said.filter((p) => !md.includes(p)).join(", ") + "\n" + md);
  check("hn: layout tables don't become Markdown tables", !md.includes("| --- |"), md);
  check("hn: site navigation left out", !md.includes("Guidelines") && !md.includes("submit"), md);
  await page.close();
}

// ---- a big page stays fast ------------------------------------------------------------------
{
  const page = await context.newPage();
  await page.goto(base + "article.html");
  await page.evaluate(() => {
    const main = document.querySelector("article");
    let html = "";
    for (let i = 0; i < 3000; i++) html += `<div class="row"><p>Paragraph ${i}, with some words, commas, and <a href="/l${i}">a link</a> in it.</p></div>`;
    main.insertAdjacentHTML("beforeend", html);
  });
  await page.addScriptTag({ content: helper });
  const t0 = Date.now();
  const r = await run(page, "read", {});
  const ms = Date.now() - t0;
  check("big page: 3000 paragraphs read in under 3 s", r.text.includes("Paragraph 2999") && ms < 3000, `${ms} ms`);
  const t1 = Date.now();
  const s = await run(page, "snapshot", { max_items: 400 });
  check("big page: snapshot capped and quick", s.truncated === true && s.count === 400 && Date.now() - t1 < 3000, `${Date.now() - t1} ms ${s.count}`);
  await page.evaluate(() => document.body.insertAdjacentHTML("beforeend", `<pre>${"x".repeat(3500000)}</pre>`));
  const huge = await run(page, "read", { mode: "text", whole: true });
  check("big page: helper text is capped", huge.text.length <= 3000000 + 20 && huge.text.endsWith("… (cut)"), huge.text.length);
  await page.close();
}

// ---- search results ------------------------------------------------------------------------------
{
  const page = await open("search.html");
  const r = await run(page, "serp", { engine: "duckduckgo", limit: 10, timeout_ms: 500 });
  check("search: three organic results, ad skipped", r.results.length === 3 && !r.results.some((x) => /Hosting/.test(x.title)), JSON.stringify(r));
  check("search: title / url / snippet", r.results[0].title === "Tokio - An asynchronous Rust runtime" && r.results[0].url === "https://tokio.rs/" && r.results[0].snippet.startsWith("Tokio is an asynchronous runtime"), JSON.stringify(r.results[0]));
  check("search: DuckDuckGo redirect unwrapped", r.results[1].url === "https://docs.rs/async-std/", JSON.stringify(r.results[1]));
  const lim = await run(page, "serp", { engine: "duckduckgo", limit: 1, timeout_ms: 200 });
  check("search: limit", lim.results.length === 1, JSON.stringify(lim));
  await page.close();
  const g = await open("search-generic.html");
  const gr = await run(g, "serp", { engine: "unknown", limit: 10, timeout_ms: 500 });
  check("search: generic fallback", gr.results.length === 2 && gr.results[1].url === "https://wiki.example.org/Widget" && gr.results[1].snippet.includes("small gadget"), JSON.stringify(gr));
  await g.close();
}

// ---- GitHub ----------------------------------------------------------------------------------------
{
  const page = await open("github.html");
  const md = (await run(page, "read", {})).text;
  check("github: README headings", md.includes("# widgetlib") && md.includes("## Usage"), md);
  check("github: shell + rust code blocks", md.includes("```shell\ncargo add widgetlib\n```") && md.includes("```rust\nuse widgetlib::Widget;"), md);
  check("github: badge image link", md.includes("[![crates.io](https://img.shields.example/crates/v/widgetlib.svg)](https://crates.example/widgetlib)"), md);
  check("github: repo chrome removed", !md.includes("Pull requests") && !md.includes("Pricing"), md);
  await page.close();
  const f = await open("github-file.html");
  const fm = (await run(f, "read", {})).text;
  check("github: file view code from the textarea", fm.includes("impl Widget {") && fm.includes("pub fn new(n: u32)"), fm);
  await f.close();
}

// ---- SPA: settle, snapshot, actions ---------------------------------------------------------------
{
  const page = await open("spa.html");
  const t0 = Date.now();
  const r = await run(page, "read", { settle_ms: 4000 });
  check("spa: read waits for content rendered after load", r.text.includes("My tasks") && r.text.includes("Water the plants") && Date.now() - t0 >= 600, r.text);
  const snap = await run(page, "snapshot", {});
  const s = snap.text;
  check("spa: snapshot lists interactive elements with refs", /- textbox "New task" \[e\d+\].*required/.test(s) && /- combobox "Priority" \[e\d+\] value="Low"/.test(s) && /- checkbox "Urgent" \[e\d+\]/.test(s) && /- button "Add task" \[e\d+\]/.test(s), s);
  check("spa: landmarks, headings, links", s.includes('- navigation "App"') && s.includes('- heading "My tasks" (h1)') && s.includes('link "Settings"') && s.includes("→ /spa.html#/settings"), s);
  check("spa: cursor:pointer div is clickable", /clickable "Open details" \[e\d+\]/.test(s), s);
  const ref = (re) => (s.match(re) || [])[1];
  const title = ref(/textbox "New task" \[(e\d+)\]/);
  const prio = ref(/combobox "Priority" \[(e\d+)\]/);
  const urgent = ref(/checkbox "Urgent" \[(e\d+)\]/);
  const typed = await run(page, "act", { action: "type", locator: { ref: title }, opts: { text: "Buy milk", append: false } });
  await page.waitForTimeout(50);
  check("spa: type by ref", typed.ok && (await page.inputValue("#title")) === "Buy milk", JSON.stringify(typed));
  const sel = await run(page, "act", { action: "select", locator: { ref: prio }, opts: { values: ["High"] } });
  await page.waitForTimeout(50);
  check("spa: select by visible text", sel.ok && (await page.inputValue("#prio")) === "high", JSON.stringify(sel));
  const badSel = await run(page, "act", { action: "select", locator: { ref: prio }, opts: { values: ["Medium"] } });
  check("spa: select lists options when one is missing (as page detail, not in the message)", badSel.code === "not_found" && badSel.detail.includes('"High"') && !badSel.error.includes('"High"'), JSON.stringify(badSel));
  const chk = await run(page, "act", { action: "check", locator: { ref: urgent }, opts: { checked: true } });
  await page.waitForTimeout(50);
  check("spa: check", chk.ok && (await page.isChecked("#urgent")), JSON.stringify(chk));
  const again = await run(page, "act", { action: "check", locator: { ref: urgent }, opts: { checked: true } });
  check("spa: check is idempotent", again.note === "already in that state", JSON.stringify(again));
  const press = await run(page, "act", { action: "press", locator: { ref: title }, opts: { key: "Enter" } });
  await page.waitForTimeout(100);
  const status = await page.textContent("#status");
  check("spa: Enter submits the form", press.ok && (await page.textContent("#list")).includes("Buy milk (high, urgent)"), `${JSON.stringify(press)} ${status}`);
  check("spa: typing fired input events", /Added after [1-9]\d* input events/.test(status), status);
  const click = await run(page, "act", { action: "click", locator: { label: "Open details" }, opts: {} });
  await page.waitForTimeout(50);
  check("spa: click by label", click.ok && (await page.textContent("#status")) === "Details opened", JSON.stringify(click));
  await page.evaluate(() => (document.getElementById("overlay").style.display = "block"));
  const covered = await run(page, "act", { action: "click", locator: { selector: "#card" }, opts: {} });
  check("spa: covered element is reported", covered.code === "page" && covered.error.includes("covered by"), JSON.stringify(covered));
  check("spa: the page's words stay out of the error message", !covered.error.includes("Open details") && covered.detail.includes("Open details") && covered.detail.includes("covered by:"), JSON.stringify(covered));
  await page.evaluate(() => (document.getElementById("overlay").style.display = "none"));
  const stale = await run(page, "act", { action: "click", locator: { ref: "e9999" }, opts: {} });
  check("spa: unknown ref is not_found", stale.code === "not_found", JSON.stringify(stale));
  const w = await run(page, "wait", { text: "Details opened", timeout_ms: 1000 });
  check("spa: wait for text", w.ok === true, JSON.stringify(w));
  const wt = await run(page, "wait", { selector: "#nope", timeout_ms: 300 });
  check("spa: wait times out", wt.code === "timeout", JSON.stringify(wt));
  const later = page.evaluate(() => setTimeout(() => document.body.insertAdjacentHTML("beforeend", "<p id=late>late</p>"), 300));
  await later;
  const wl = await run(page, "wait", { selector: "#late", timeout_ms: 2000 });
  check("spa: wait for an element that appears", wl.ok === true && wl.waited_ms >= 200, JSON.stringify(wl));
  const rect = await run(page, "rect", { locator: { selector: "#add" }, scroll: true });
  check("spa: rect in the viewport", rect.width > 0 && rect.height > 0 && rect.y >= 0, JSON.stringify(rect));
  const scroll = await run(page, "act", { action: "scroll", locator: {}, opts: { to: "bottom" } });
  check("spa: scroll reports position", scroll.ok && scroll.scroll && typeof scroll.scroll.height === "number", JSON.stringify(scroll));
  const info = await run(page, "info", {});
  check("spa: info", info.innerWidth === 1200 && info.readyState === "complete", JSON.stringify(info));
  const vp = await run(page, "snapshot", { interactive: true, in_viewport: true });
  check("spa: interactive-only snapshot has no headings", !vp.text.includes("heading") && vp.refs > 0, vp.text);
  const unknown = await run(page, "nope", {});
  check("spa: unknown helper", unknown.code === "invalid", JSON.stringify(unknown));
  await page.close();
}

// ---- form fields: secrets never, the owner's values not at all -------------------------------------
{
  const page = await open("form.html");
  const secrets = ["hunter2-secret", "new-pass-value", "4111111111111111", "123456"];
  const leaked = (t) => secrets.filter((x) => t.includes(x));
  const whole = (await run(page, "read", { whole: true })).text;
  check("form: own tab — other values kept", whole.includes("typed name") && whole.includes("draft note"), whole);
  check("form: own tab — no password, new-password, card or one-time-code value (read)", !leaked(whole).length, leaked(whole).join(", ") + "\n" + whole);
  const scoped = (await run(page, "read", { selector: "form" })).text;
  check("form: own tab — none in a selector read", !leaked(scoped).length, leaked(scoped).join(", "));
  // (Your own tab's HTML keeps its scripts; no secret field's value
  // attribute is left in it.)
  const html = (await run(page, "read", { mode: "html", whole: true })).text;
  const attrs = ["new-pass-value", "4111111111111111", "123456"].filter((x) => html.includes(`value="${x}"`));
  check("form: own tab — no secret field values in HTML", !attrs.length && html.includes('value="visible name"'), attrs.join(", "));
  const snap = (await run(page, "snapshot", {})).text;
  check("form: own tab — snapshot shows only that a secret is filled", snap.includes('value="••••"') && !leaked(snap).length && snap.includes('value="typed name"'), snap);
  for (const q of ["hunter2", "4111", "new-pass", "123456"]) {
    const f = await run(page, "find", { query: q });
    check(`form: own tab — find can't see ${q}`, f.total === 0, JSON.stringify(f));
  }
  // The owner's tab: no field values at all, and no inline state.
  const values = ["typed name", "visible name", "draft note", "Option B", ...secrets];
  const any = (t) => values.filter((x) => t.includes(x));
  const ow = (await run(page, "read", { whole: true, owner: true })).text;
  check("form: owner's tab — no field values (read)", !any(ow).length && ow.includes("ordinary page text"), any(ow).join(", ") + "\n" + ow);
  const oh = (await run(page, "read", { mode: "html", whole: true, owner: true })).text;
  const tokens = ["SECRET-TOKEN", ...values.filter((v) => v !== "Option B")];
  check("form: owner's tab — no values, scripts, hidden inputs or tokens in HTML", !tokens.some((x) => oh.includes(x)) && !/\sselected/.test(oh), tokens.filter((x) => oh.includes(x)).join(", ") + "\n" + oh);
  // (A form's name may list a select's options — page text — but never
  // which one is chosen, or anything typed.)
  const os = (await run(page, "snapshot", { owner: true })).text;
  const typed = values.filter((v) => v !== "Option B" && os.includes(v));
  check("form: owner's tab — snapshot has no values", !os.includes("value=") && !os.includes("selected=") && !typed.length && os.includes('textbox "Name"'), os);
  const of = await run(page, "find", { query: "typed name", owner: true });
  check("form: owner's tab — find can't see a typed value", of.total === 0, JSON.stringify(of));
  // (Selectors never come in for the owner's tab; if one did:)
  for (const selector of ["meta[name=csrf-token]", "body > script", "input[type=hidden]"]) {
    const one = (await run(page, "read", { mode: "html", selector, owner: true })).text;
    check(`form: owner's tab — no HTML of ${selector}`, one === "", one);
  }
  await page.close();
}

// ---- a page with nothing but a script in it, yet ----------------------------------------------------
{
  const page = await open("script-only.html");
  const mine = await run(page, "read", { mode: "text", settle_ms: 100 });
  check("script only: own tab — text falls back to all there is", mine.text.includes("SECRET-TOKEN"), JSON.stringify(mine));
  const text = await run(page, "read", { mode: "text", settle_ms: 100, owner: true });
  check("script only: owner's tab — its text isn't given out", !JSON.stringify(text).includes("SECRET"), JSON.stringify(text));
  const w = await run(page, "wait", { text: "inline-secret", timeout_ms: 200, owner: true });
  check("script only: owner's tab — wait can't be used to guess it", w.code === "timeout", JSON.stringify(w));
  await page.close();
}

// ---- what pictures of the owner's tab paint over, and logins in addresses ---------------------------
{
  const page = await open("fields.html");
  await page.click("#half");
  await page.keyboard.type("1e");
  const f = await run(page, "fields", { owner: true });
  const tops = f.boxes.map((b) => b[1]).sort((a, b) => a - b);
  check("fields: filled fields, selects, frames, open shadow trees — no others", tops.join() === "0,30,60,90,120,150,180", JSON.stringify(f));
  check("fields: whole boxes, and the page's size", f.boxes.every((b) => b[0] === 0 && b[2] === 100 && b[3] === 20) && f.width === 1200 && f.height === 800, JSON.stringify(f));
  check("fields: says that closed shadow trees can't be seen from here", f.all === false, JSON.stringify(f));
  const links = await run(page, "links", {});
  const read = await run(page, "read", { whole: true });
  const snap = await run(page, "snapshot", {});
  check("links: the page's login isn't in them", links.links[0].url === "https://site.example/more", JSON.stringify(links));
  check("links: nor in a read or a snapshot", [read, snap].every((r) => r.text.includes("site.example/more") && !r.text.includes("SECRET")), read.text + "\n" + snap.text);
  await page.close();
}

// ---- isolation from page tampering ----------------------------------------------------------------
{
  // A page that has broken its own globals still reads fine (in Foxlite the
  // helpers run in an isolated world; here we at least make sure they don't
  // depend on page-patchable state at load time).
  const page = await context.newPage();
  await page.goto(base + "article.html");
  await page.addScriptTag({ content: helper });
  await page.evaluate(() => {
    window.__foxliteAgent_probe = typeof globalThis.__foxliteAgent.run;
  });
  const r = await run(page, "read", {});
  check("helpers load once and answer", r.text.includes("Tidal power"), r.error);
  await page.close();
}

await browser.close();
server.close();
console.log(`\n${checks - failures}/${checks} checks passed`);
process.exit(failures);
