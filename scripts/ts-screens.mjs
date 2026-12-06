// Reference screenshots of the TS app, for UI parity work.
// Runs on the build Codespace (see scripts/ts-screens):
//   node ts-screens.mjs <baseUrl> <outDir>
// Captures each screen at 1440x900; long transcripts are captured at several
// scroll positions of their scroller. Uses the golden test data only.
import { chromium } from "playwright";
import fs from "node:fs";

const [base = "http://localhost:3000", out = "/tmp/ts-screens"] = process.argv.slice(2);
fs.mkdirSync(out, { recursive: true });

const TEACH = "chat_mv27rrra_feff23b6";
const PRACTICE = "chat_mv293wv5_10656952";

const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, colorScheme: "dark" });
page.on("pageerror", (e) => console.error("pageerror", e.message));

async function settle() {
	await page.waitForLoadState("networkidle").catch(() => {});
	await page.waitForTimeout(1500);
}

async function shot(name) {
	await page.screenshot({ path: `${out}/${name}.png` });
	console.log("shot", name);
}

/** Scroll the biggest scroller through the transcript, one shot per step. */
async function scrollShots(name, max = 8) {
	const handle = await page.evaluateHandle(() => {
		let best = null;
		for (const el of document.querySelectorAll("*")) {
			const s = getComputedStyle(el);
			if (!/(auto|scroll)/.test(s.overflowY)) continue;
			if (el.scrollHeight - el.clientHeight < 50) continue;
			if (!best || el.scrollHeight > best.scrollHeight) best = el;
		}
		return best;
	});
	const el = handle.asElement();
	if (!el) return shot(`${name}-0`);
	await el.evaluate((e) => e.scrollTo(0, 0));
	for (let i = 0; i < max; i++) {
		await page.waitForTimeout(600);
		await shot(`${name}-${i}`);
		const done = await el.evaluate((e) => {
			const before = e.scrollTop;
			e.scrollBy(0, e.clientHeight * 0.85);
			return e.scrollTop === before;
		});
		if (done) break;
	}
}

for (const [name, path] of [
	["home", "/"],
	["new-teach", "/chat/new"],
	["new-practice", "/chat/new?mode=practice"],
]) {
	await page.goto(base + path);
	await settle();
	await shot(name);
}

/** Start at the bottom (the transcript sticks there) and wheel upward. */
async function wheelShots(name, max = 14) {
	await page.mouse.move(860, 400);
	for (let i = 0; i < max; i++) {
		await page.waitForTimeout(700);
		await shot(`${name}-up${String(i).padStart(2, "0")}`);
		await page.mouse.wheel(0, -650);
	}
}

for (const [name, id] of [["teach", TEACH], ["practice", PRACTICE]]) {
	await page.goto(`${base}/chat/${id}`);
	await settle();
	await scrollShots(name);
	await page.goto(`${base}/chat/${id}`);
	await settle();
	await wheelShots(name, name === "teach" ? 40 : 14);
}

// Chats cut right after a posed question, so the dock shows it.
for (const name of ["pending-probe", "pending-recall", "pending-quiz", "pending-explain", "pending-ask"]) {
	await page.goto(`${base}/chat/chat_${name.replace("-", "")}_00000001`);
	await settle();
	await shot(name);
}

// Settings dialog (Mod+,), every tab.
await page.goto(`${base}/chat/${TEACH}`);
await settle();
await page.keyboard.press("Control+Comma");
await page.waitForTimeout(1200);
await shot("settings-0");
const tabs = await page.locator('[role="dialog"] [role="tab"], [role="dialog"] nav button').all();
for (let i = 0; i < tabs.length && i < 10; i++) {
	await tabs[i].click().catch(() => {});
	await page.waitForTimeout(700);
	await shot(`settings-${i + 1}`);
}
await page.keyboard.press("Escape");

// Session context menu and model picker on the teaching page.
await page.locator("aside a, nav a").filter({ hasText: "test session" }).first().click({ button: "right" }).catch(() => {});
await page.waitForTimeout(600);
await shot("sidebar-menu");
await page.keyboard.press("Escape");

await browser.close();
