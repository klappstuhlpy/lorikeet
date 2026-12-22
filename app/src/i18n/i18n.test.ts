import { expect, test } from "vitest";
import { get } from "svelte/store";
import en from "./en.json";
import de from "./de.json";
import { locale, resolveLocale, t, translate } from "./index";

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
