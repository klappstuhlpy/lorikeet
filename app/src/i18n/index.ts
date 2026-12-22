// Flat-key catalogs, English as source and fallback. Adding a language: add <tag>.json,
// register it in CATALOGS and NAMES.
import { derived, writable } from "svelte/store";
import de from "./de.json";
import en from "./en.json";

export type Language = "system" | "en" | "de";
type Catalog = Partial<Record<string, string>>;
type Params = Record<string, string | number>;

const CATALOGS: Record<string, Catalog> = { en, de };
/** Each language in its own name, for the picker. */
export const NAMES: Record<string, string> = { en: "English", de: "Deutsch" };
export const SUPPORTED = Object.keys(CATALOGS);

export function resolveLocale(tag: string): string {
  const base = tag.toLowerCase().split(/[-_]/)[0];
  return SUPPORTED.includes(base) ? base : "en";
}

export function translate(catalog: Catalog, lang: string, key: string, params: Params = {}): string {
  let k = key;
  if (typeof params.count === "number") {
    const plural = `${key}.${new Intl.PluralRules(lang).select(params.count)}`;
    k = plural in catalog || plural in en ? plural : `${key}.other`;
  }
  const text = catalog[k] ?? (en as Catalog)[k] ?? key;
  return text.replace(/\{(\w+)\}/g, (all, name) => String(params[name] ?? all));
}

export const locale = writable<Language>("system");
/** The language in force, e.g. "de". */
export const active = derived(locale, (l) =>
  resolveLocale(l === "system" ? (globalThis.navigator?.language ?? "en") : l),
);
export const t = derived(active, (lang) => (key: string, params?: Params) => translate(CATALOGS[lang], lang, key, params));

/** The backend reports `code` or `code:detail`. Anything unknown keeps its raw text as detail. */
export function explain(tr: (key: string) => string, error: string): { text: string; detail: string } {
  const [code] = error.split(":", 1);
  if (`error.${code}` in en) return { text: tr(`error.${code}`), detail: error.slice(code.length + 1) };
  return { text: tr("error.unknown"), detail: error };
}
