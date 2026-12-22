import { expect, test } from "vitest";
import { get } from "svelte/store";
import en from "./en.json";
import de from "./de.json";
import { explain, locale, resolveLocale, t, translate } from "./index";
import { derived, readable } from "svelte/store";
import { parse } from "svelte/compiler";

const tEn = derived(readable("en"), (l) => (k: string) => translate(en, l, k));

const holes = (s: string) => (s.match(/\{\w+\}/g) ?? []).sort().join();

test("system tags map to the nearest supported language", () => {
  expect(resolveLocale("de-AT")).toBe("de");
  expect(resolveLocale("de_CH")).toBe("de");
  expect(resolveLocale("en-GB")).toBe("en");
  expect(resolveLocale("fr")).toBe("en");
  expect(resolveLocale("")).toBe("en");
});

test("catalogs have the same keys and placeholders", () => {
  expect(de._review).toBe("machine");
  expect(Object.keys(de).filter((k) => k !== "_review").sort()).toEqual(Object.keys(en).sort());
  for (const k of Object.keys(en) as (keyof typeof en)[]) expect(holes(de[k]), k).toBe(holes(en[k]));
});

test("placeholders, plurals and fallback", () => {
  expect(translate({}, "en", "transport.startOn", { name: "TV {name}" })).toBe("Start on TV {name}"); // de missing: English
  expect(translate(de, "de", "transport.startOn", { name: "TV" })).toContain("TV");
  expect(translate(en, "en", "devices.count", { count: 1 })).toBe("1 device");
  expect(translate(en, "en", "devices.count", { count: 2 })).toBe("2 devices");
  expect(translate(en, "en", "no.such.key")).toBe("no.such.key");
});

test("switching the locale updates $t", () => {
  locale.set("de");
  expect(get(t)("settings.title")).toBe("Einstellungen");
  locale.set("en");
  expect(get(t)("settings.title")).toBe("Settings");
});

test("backend codes become sentences, unknown ones keep their detail", () => {
  expect(explain(get(tEn), "wrong_pin")).toEqual({ text: "Wrong PIN.", detail: "" });
  expect(explain(get(tEn), "capture_failed:E_FAIL: no")).toEqual({ text: "The screen could not be captured.", detail: "E_FAIL: no" });
  expect(explain(get(tEn), "boom happened")).toEqual({ text: "Something went wrong.", detail: "boom happened" });
});

/** Visible text and labels in components must come from the catalogs. */
test("no hard-coded UI text in components", () => {
  const files = import.meta.glob("../*.svelte", { query: "?raw", import: "default", eager: true }) as Record<string, string>;
  expect(Object.keys(files).length).toBeGreaterThan(1);
  const bad: string[] = [];
  const letters = (s: string) => /\p{L}{2}/u.test(s.replace(/Lorikeet/g, ""));
  const walk = (n: any, file: string) => {
    if (!n || typeof n !== "object") return;
    if (Array.isArray(n)) return n.forEach((c) => walk(c, file));
    if (n.type === "Text" && letters(n.data)) bad.push(`${file}: ${n.data.trim()}`);
    if (n.type === "Attribute") {
      if (["aria-label", "title", "placeholder", "alt"].includes(n.name)) walk(n.value, file);
      return;
    }
    for (const [k, v] of Object.entries(n)) if (k !== "css" && k !== "instance" && k !== "module") walk(v, file);
  };
  for (const [file, source] of Object.entries(files)) walk(parse(source, { modern: true }).fragment, file);
  expect(bad).toEqual([]);
});
