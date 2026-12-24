# Audio Output (Apple TV or PC) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** While mirroring, sound plays in one place: on the Apple TV (default) or on the PC.

**Architecture:** `Controller` decides whether the PC should be muted and tells the `Backend` only when that changes. `Real` mutes the default render device through a guard in `lorikeet-audio` whose drop restores it. The UI relabels the existing `share_audio` switch.

**Tech Stack:** Rust (`windows` 0.61, `IAudioEndpointVolume`), Svelte 5.

**Spec:** `docs/superpowers/specs/2026-12-24-audio-output-design.md`

## Global Constraints

- No new setting and no new dependency. `share_audio` default stays `true`.
- UI strings live in `en.json` and `de.json`, same keys in both.
- Commit messages carry no Claude co-author line.
- Loopback keeps capturing while muted: checked on the target PC on 2026-12-24 (peak 7833 muted, 8702 unmuted).

## Review Focus

- PC already muted by the user: stays muted after Stop. (Task 1, `mute_output` returns `None`.)
- Volume slider moved while streaming after the user unmuted the PC by hand: must not re-mute. (Task 1 test.)
- Loopback failed to start: PC is not muted, or there is no sound anywhere. (Task 1, `Real`.)
- Default device changes mid-stream: the device that was muted is the one unmuted. (Task 1, guard keeps the device id.)
- Quit or receiver vanishing while streaming: PC is unmuted. (Task 1 test.)

---

### Task 1: Mute the PC while the TV plays

**Files:**
- Create: `crates/lorikeet-audio/src/mute.rs`
- Modify: `crates/lorikeet-audio/src/lib.rs` (module and re-export), `crates/lorikeet-audio/Cargo.toml` (feature `Win32_Media_Audio_Endpoints`)
- Modify: `app/src-tauri/src/lib.rs`, `app/src-tauri/src/shell.rs`
- Test: `app/src-tauri/tests/commands.rs`

**Interfaces:**
- Produces: `lorikeet_audio::mute_output() -> Option<Muted>`. `None` when already muted or on any device error. `Drop for Muted` unmutes the same device (stored id, `IMMDeviceEnumerator::GetDevice`). Each call does its own `CoInitializeEx` and uninitialises only if that succeeded. `Muted` is `Send`.
- Produces: `Backend::set_pc_muted(&self, muted: bool)`.

- [ ] **Step 1: Write the failing test**

Add to `Fake`: field `pc: Arc<Mutex<Vec<bool>>>` and

```rust
fn set_pc_muted(&self, muted: bool) {
    self.pc.lock().unwrap().push(muted);
}
```

```rust
#[tokio::test]
async fn the_pc_is_muted_only_while_the_tv_plays_its_sound() {
    let (c, _) = ctl(paired());
    let pc = c.backend().pc.clone();
    let seen = || pc.lock().unwrap().clone();
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "streaming").await;
    assert_eq!(seen(), [true]);
    c.set_volume(40);
    c.set_mute(true); // mutes the TV, not the choice of where sound goes
    assert_eq!(seen(), [true], "told only about changes");
    c.pause_mirror(true).unwrap();
    c.pause_mirror(false).unwrap();
    assert_eq!(seen(), [true, false, true]);
    let to = |share_audio| Settings { share_audio, ..c.settings() };
    c.set_settings(to(false)).unwrap();
    c.set_settings(to(true)).unwrap();
    assert_eq!(seen(), [true, false, true, false, true]);
    c.set_source(Source::File { path: "a.mp4".into() }).await.unwrap();
    assert_eq!(seen().last(), Some(&false), "a file leaves the PC alone");
    c.set_source(Source::Audio).await.unwrap();
    assert_eq!(seen().last(), Some(&true));
    c.stop_mirror().await;
    assert_eq!(seen().last(), Some(&false));
}

#[tokio::test]
async fn the_pc_is_unmuted_when_the_receiver_vanishes() {
    let (c, _) = ctl(Fake {
        vanish_after: Some(Duration::from_millis(50)),
        ..paired()
    });
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "error:receiver_disconnected").await;
    assert_eq!(*c.backend().pc.lock().unwrap(), [true, false]);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p app --test commands`
Expected: compile error, `set_pc_muted` is not a member of trait `Backend`.

- [ ] **Step 3: Controller logic in `lib.rs`**

Add `set_pc_muted` to `Backend`, `pc_muted: bool` to `Inner`, and `fn sync_pc(&self, i: &mut Inner)` on `Shared<B>` (needs `B: Backend`). Wanted: `state == "streaming" && !controls.paused() && settings.share_audio && !matches!(source, Source::File { .. })`. Call the backend only when it differs from `pc_muted`. Call `sync_pc` at the end of `set_locked`, in `pause_mirror` after `set_paused`, and in `apply` after assigning `i.settings` but before the "unchanged" early return.

- [ ] **Step 4: `mute_output` and `Real::set_pc_muted`**

`Real` gets `muted: Mutex<Option<lorikeet_audio::Muted>>` and `loopback: AtomicBool` (set in `mirror` from `system.is_some()`). `set_pc_muted(on)`: if `on && loopback`, keep the existing guard or take `mute_output()`; otherwise drop the guard.

- [ ] **Step 5: Run tests**

Run: `cargo test -p app -p lorikeet-audio && cargo clippy -p app -p lorikeet-audio --all-targets -- -D warnings`
Expected: all pass, no warnings.

- [ ] **Step 6: Commit**

```bash
git add crates/lorikeet-audio app/src-tauri Cargo.lock
git commit -m "feat(app): mute the PC while the TV plays its sound"
```

### Task 2: "Sound: Apple TV / PC" switch

**Files:**
- Modify: `app/src/App.svelte` (bottom bar button), `app/src/SettingsView.svelte` (Sharing group), `app/src/i18n/en.json`, `app/src/i18n/de.json`, `docs/usage.md` (lines 13, 33, 64)

**Interfaces:**
- Consumes: `settings.share_audio`; `true` means Apple TV.

- [ ] **Step 1: Strings**

| key | en | de |
|-----|----|----|
| `transport.audio` | Sound | Ton |
| `audio.tv` | Apple TV | Apple TV |
| `audio.pc` | PC | PC |

- [ ] **Step 2: UI**

Bottom bar: icon `tv` when `share_audio`, else `display`; `title` and `aria-label` are `"Sound: Apple TV"` / `"Sound: PC"` built from the keys above; drop `aria-pressed`; click toggles. Settings: replace the `share_audio` toggle with `choice($t("transport.audio"), "share_audio", [[true, $t("audio.tv")], [false, $t("audio.pc")]])`.

- [ ] **Step 3: Docs**

`usage.md`: describe the switch, that the PC is muted while the TV plays and restored on Stop/Pause, the media-file exception, and that a crash leaves the PC muted.

- [ ] **Step 4: Verify**

Run: `npm --prefix app test && npm --prefix app run build`
Expected: tests pass, build succeeds.

- [ ] **Step 5: Commit**

```bash
git add app/src docs/usage.md
git commit -m "feat(app): choose whether sound plays on the Apple TV or the PC"
```

## After the tasks

Manual check with the Apple TV: start, hear sound only on the TV; switch to PC and back; pause; stop; confirm the PC's mute state is as before.
