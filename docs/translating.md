# Translating Lorikeet

The UI catalogs are flat JSON files in `app/src/i18n/`. English (`en.json`) is the source
and the fallback for any missing key.

1. Copy `en.json` to `<tag>.json` (for example `fr.json`) and translate the values.
2. Keep `{placeholders}` as they are. Plurals use `key.one` / `key.other`, plus whatever
   `Intl.PluralRules` needs for the language.
3. Register the file in `CATALOGS` and `NAMES` in `app/src/i18n/index.ts`, and add the value to
   `Language` in `app/src-tauri/src/settings.rs`, `app/src/types.ts` and the installer
   languages in `tauri.conf.json`.
4. Run `npm test` in `app/`. It checks keys and placeholders (extend the parity test to the new
   file) and that no component contains hard-coded text.
5. If a model or machine wrote it, put `"_review": "machine"` at the top until a native speaker
   has checked it. German is currently in that state.

Device names, window titles and other data are never translated. The command line tool and the
logs are English only.
