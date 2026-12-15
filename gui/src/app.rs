use crate::theme::*;
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ExternalPaths, FocusHandle, FontWeight, PathPromptOptions, Rgba,
    SharedString, Window, actions, div, prelude::*, px, relative, rgb, rgba,
};
use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use yeet::compress::{self, CompressOptions, CompressStats};
use yeet::extract::{self, ExtractOptions, ExtractStats};
use yeet::format::{self, Codec};
use yeet::progress::{self, Phase, Progress};
use yeet::unzip;
use yeet::util::human;

// Keyboard shortcuts (bound in main.rs within the "Yeet" key context).
actions!(yeet, [Open, Cancel, Reveal, NewJob]);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Fast,
    Balanced,
    Small,
}

impl Preset {
    const ALL: [Preset; 3] = [Preset::Fast, Preset::Balanced, Preset::Small];

    fn label(self) -> &'static str {
        match self {
            Preset::Fast => "Fast",
            Preset::Balanced => "Balanced",
            Preset::Small => "Small",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Preset::Fast => "LZ4 everywhere. Bigger, ridiculously fast.",
            Preset::Balanced => "zstd where it pays off, LZ4 or raw elsewhere.",
            Preset::Small => "zstd 12. Smaller, takes its sweet time.",
        }
    }

    fn level(self) -> i32 {
        if self == Preset::Small { 12 } else { 3 }
    }
}

enum Outcome {
    Compressed { stats: CompressStats, output: PathBuf },
    Extracted { stats: ExtractStats, reveal: PathBuf },
}

struct Running {
    compressing: bool,
    name: SharedString,
    progress: Arc<Progress>,
    started: Instant,
}

enum Screen {
    Idle,
    Running(Running),
    Done(Outcome),
    Failed { title: SharedString, message: SharedString },
}

pub struct YeetApp {
    screen: Screen,
    preset: Preset,
    dedup: bool,
    notice: Option<SharedString>,
    pub focus: FocusHandle,
}

impl YeetApp {
    pub fn new(cx: &mut App) -> Self {
        Self { screen: Screen::Idle, preset: Preset::Balanced, dedup: true, notice: None, focus: cx.focus_handle() }
    }

    /// Canned states for offscreen snapshots (see examples/snapshot.rs).
    #[doc(hidden)]
    pub fn demo(which: &str, cx: &mut App) -> Self {
        let mut app = Self::new(cx);
        app.screen = match which {
            "running" => {
                let p = Arc::new(Progress::new());
                p.set_totals(1_363_148_800, 66_166);
                p.set_phase(Phase::Working);
                p.add(842_000_000, 40_871);
                Screen::Running(Running {
                    compressing: true,
                    name: "stable-aarch64-apple-darwin".into(),
                    progress: p,
                    started: Instant::now() - Duration::from_millis(480),
                })
            }
            "done" => Screen::Done(Outcome::Compressed {
                stats: CompressStats {
                    entries: 70_102,
                    files: 66_166,
                    input_bytes: 1_363_148_800,
                    archive_bytes: 187_800_000,
                    blocks: [41, 12, 588],
                    dedup_bytes: 24_100_000,
                    block_size: 1 << 20,
                    threads: 10,
                    elapsed: Duration::from_millis(795),
                },
                output: PathBuf::from("/Users/you/stable-aarch64-apple-darwin.yeet"),
            }),
            "extracted" => Screen::Done(Outcome::Extracted {
                stats: ExtractStats { entries: 70_102, bytes: 1_363_148_800, elapsed: Duration::from_millis(1849) },
                reveal: PathBuf::from("/Users/you/stable-aarch64-apple-darwin"),
            }),
            "failed" => Screen::Failed {
                title: "Couldn't unyeet that".into(),
                message: "block 17 failed its checksum (archive corrupt)".into(),
            },
            "notice" => {
                app.notice = Some("Cancelled. Nothing was yeeted.".into());
                Screen::Idle
            }
            _ => Screen::Idle,
        };
        app
    }

    fn is_running(&self) -> bool {
        matches!(self.screen, Screen::Running(_))
    }

    /// Drop or pick: one .yeet file means extract, anything else means compress.
    fn start(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() || self.is_running() {
            return;
        }
        self.notice = None;
        let progress = Arc::new(Progress::new());
        let p = progress.clone();
        let is_archive = paths.len() == 1 && paths[0].is_file() && is_extractable(&paths[0]);
        let name: SharedString = match paths.as_slice() {
            [one] => display_name(one).into(),
            many => format!("{} items", many.len()).into(),
        };

        let job = if is_archive {
            let archive = paths[0].clone();
            cx.background_executor().spawn(async move {
                let (dest, reveal) = extract_target(&archive)?;
                let stats = extract::run(&ExtractOptions { archive, dest, threads: 0, progress: Some(p) })?;
                Ok(Outcome::Extracted { stats, reveal })
            })
        } else {
            let (preset, dedup) = (self.preset, self.dedup);
            cx.background_executor().spawn(async move {
                let output = compress_target(&paths);
                let stats = compress::run(&CompressOptions {
                    inputs: paths,
                    output: output.clone(),
                    level: preset.level(),
                    fast: preset == Preset::Fast,
                    threads: 0,
                    block_size: None,
                    dedup,
                    progress: Some(p),
                })?;
                Ok(Outcome::Compressed { stats, output })
            })
        };

        cx.spawn(async move |this, cx| {
            let result: io::Result<Outcome> = job.await;
            this.update(cx, |this, cx| this.finish(result, cx)).ok();
        })
        .detach();

        // Repaint ~30x/s while running so the progress bar moves.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(33)).await;
                let running = this.update(cx, |this, cx| {
                    cx.notify();
                    this.is_running()
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        })
        .detach();

        self.screen = Screen::Running(Running { compressing: !is_archive, name, progress, started: Instant::now() });
        cx.notify();
    }

    fn finish(&mut self, result: io::Result<Outcome>, cx: &mut Context<Self>) {
        let compressing = matches!(&self.screen, Screen::Running(r) if r.compressing);
        self.screen = match result {
            Ok(outcome) => Screen::Done(outcome),
            Err(e) if progress::is_cancelled(&e) => {
                self.notice = Some("Cancelled. Nothing was yeeted.".into());
                if !compressing {
                    self.notice = Some("Cancelled. Some files may already have been extracted.".into());
                }
                Screen::Idle
            }
            Err(e) => Screen::Failed {
                title: if compressing { "Couldn't yeet that" } else { "Couldn't unyeet that" }.into(),
                message: e.to_string().into(),
            },
        };
        cx.notify();
    }

    /// Open files from outside (Finder "Open With", the File menu).
    pub fn open_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if !self.is_running() {
            self.screen = Screen::Idle;
        }
        self.start(paths, cx);
    }

    /// Show the file picker (Cmd+O).
    pub fn choose(&mut self, cx: &mut Context<Self>) {
        if !self.is_running() {
            self.pick(cx);
        }
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some("Yeet".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                this.update(cx, |this, cx| this.start(paths, cx)).ok();
            }
        })
        .detach();
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.screen = Screen::Idle;
        cx.notify();
    }

    fn reveal_target(&self) -> Option<PathBuf> {
        match &self.screen {
            Screen::Done(Outcome::Compressed { output, .. }) => Some(output.clone()),
            Screen::Done(Outcome::Extracted { reveal, .. }) => Some(reveal.clone()),
            _ => None,
        }
    }

    fn on_cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        match &self.screen {
            Screen::Running(r) => r.progress.cancel(),
            Screen::Done(_) | Screen::Failed { .. } => self.reset(cx),
            Screen::Idle => {}
        }
    }

    fn on_reveal(&mut self, _: &Reveal, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.reveal_target() {
            cx.reveal_path(&p);
        }
    }

    fn on_new(&mut self, _: &NewJob, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_running() {
            self.reset(cx);
        }
    }

    fn on_open(&mut self, _: &Open, _: &mut Window, cx: &mut Context<Self>) {
        self.choose(cx);
    }

    // ---------- rendering ----------

    fn top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let cores = cores();
        let locked = self.is_running();
        let (state_color, state) = match &self.screen {
            Screen::Running(_) => (amber(), "working"),
            Screen::Failed { .. } => (bad(), "error"),
            _ => (good(), "ready"),
        };
        div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .h(px(68.))
            .mt(px(6.))
            .pl(px(92.))
            .pr(px(28.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .size(px(32.))
                            .rounded_full()
                            .bg(ink())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(15.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(on_dark())
                            .child("↗"),
                    )
                    .child(div().text_size(px(16.)).font_weight(FontWeight::MEDIUM).child("yeet")),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div().flex().gap(px(6.)).when(locked, |d| d.opacity(0.5)).children(Preset::ALL.into_iter().map(|p| {
                            pill_tab(p.label(), p.label(), p == self.preset).w(px(92.)).on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    if !this.is_running() {
                                        this.preset = p;
                                        cx.notify();
                                    }
                                },
                            ))
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(round_button("open", "+").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.choose(cx))))
                    .child(
                        pill_tab("dedup-toggle", if self.dedup { "Dedup on" } else { "Dedup off" }, self.dedup)
                            .h(px(32.))
                            .px(px(14.))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_dedup(cx))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(9.))
                            .ml(px(4.))
                            .child(
                                div()
                                    .size(px(32.))
                                    .rounded_full()
                                    .bg(rgb(0xffffff))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(dot(state_color).size(px(9.))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).child(state))
                                    .child(div().text_size(px(10.5)).text_color(ink_3()).child(format!("{cores} cores"))),
                            ),
                    ),
            )
    }

    fn dash(&self, cx: &mut Context<Self>) -> Dash {
        let cores = cores();
        match &self.screen {
            Screen::Idle => {
                let pi = Preset::ALL.iter().position(|&p| p == self.preset).unwrap_or(1);
                let (lv, lu) = match self.preset {
                    Preset::Fast => ("lz4", ""),
                    Preset::Balanced => ("3", "zstd"),
                    Preset::Small => ("12", "zstd"),
                };
                Dash {
                    title: "Drop & yeet".into(),
                    tags: vec![
                        pill_tab("choose", "Choose files", true)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick(cx)))
                            .into_any_element(),
                        pill_tab("formats", ".yeet · .zip", false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick(cx)))
                            .into_any_element(),
                    ],
                    kicker: match &self.notice {
                        Some(n) => (n.to_string(), String::new()),
                        None => ("ready".into(), "to go".into()),
                    },
                    big: (cores.to_string(), String::new()),
                    side: ("cores, all of".into(), "them, every time".into()),
                    gauge: Some(0.7),
                    wide: vec![
                        wide("↓", "Compress", "files, folders", "drop", "", Some(arrow_button("w-compress", false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick(cx))))),
                        wide("↑", "Extract", "an archive", ".zip", "or .yeet", Some(arrow_button("w-extract", false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick(cx))))),
                    ],
                    tiles: vec![
                        tile(true, "◆", "Compression", lv, lu, Some(dots(&[pi == 0, pi == 1, pi == 2], true).into_any_element()), Some(
                            arrow_button("t-preset", true).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if !this.is_running() {
                                    let i = Preset::ALL.iter().position(|&p| p == this.preset).unwrap_or(0);
                                    this.preset = Preset::ALL[(i + 1) % 3];
                                    cx.notify();
                                }
                            })),
                        )),
                        tile(false, "≈", "Dedup", if self.dedup { "On" } else { "Off" }, "", Some(dots(&[self.dedup], false).into_any_element()), Some(
                            arrow_button("t-dedup", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_dedup(cx))),
                        )),
                        tile(false, "#", "Threads", cores.to_string(), "", Some(bars(&vec![1.0; cores.min(12)], false).into_any_element()), None),
                        tile(false, "○", "Overwrites", "0", "ever", Some(dots(&[false; 5], false).into_any_element()), None),
                        tile(false, "✓", "Checksums", "100", "%", Some(bars(&[0.2, 0.35, 0.3, 0.6, 0.5, 0.9, 1.0], false).into_any_element()), None),
                        tile(false, "⌘", "Open", "⌘O", "", None, Some(
                            arrow_button("t-open", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick(cx))),
                        )),
                    ],
                }
            }
            Screen::Running(r) => {
                let s = r.progress.snapshot();
                let secs = r.started.elapsed().as_secs_f64();
                let rate = s.done_bytes as f64 / secs.max(0.001);
                let (phase, pi) = match s.phase {
                    Phase::Scanning => (if r.compressing { "Scanning" } else { "Reading" }, 0),
                    Phase::Working => (if r.compressing { "Compressing" } else { "Extracting" }, 1),
                    Phase::Finishing => ("Finishing", 2),
                };
                let remaining = if s.phase == Phase::Working && rate > 0.0 && s.done_bytes > 0 {
                    fmt_secs((s.total_bytes - s.done_bytes) as f64 / rate)
                } else {
                    "—".into()
                };
                let (rv, ru) = split(format!("{}/s", human(rate as u64)));
                let (dv, du) = split(human(s.done_bytes));
                let (ev, eu) = split(fmt_secs(secs));
                let (mv, mu) = split(remaining);
                Dash {
                    title: phase.into(),
                    tags: vec![
                        pill_tab("job", r.name.clone(), true).max_w(px(210.)).overflow_hidden().into_any_element(),
                        pill_tab("cancel", "Cancel  esc", false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                                if let Screen::Running(r) = &this.screen {
                                    r.progress.cancel();
                                }
                            }))
                            .into_any_element(),
                    ],
                    kicker: (dv.clone(), format!("{du} of {}", human(s.total_bytes))),
                    big: (format!("{:.0}", s.fraction() * 100.0), "%".into()),
                    side: (format!("{rv} {ru}"), format!("{} files", group(s.done_files))),
                    gauge: Some(s.fraction()),
                    wide: vec![
                        wide("◷", "Time", "remaining", mv, mu, None),
                        wide("≡", "Data", "done", dv, du, None),
                    ],
                    tiles: vec![
                        tile(true, "↗", "Throughput", rv, ru, Some(meter(s.fraction(), true).into_any_element()), None),
                        tile(false, "#", "Files", group(s.done_files), format!("of {}", group(s.total_files)), None, None),
                        tile(false, "◷", "Elapsed", ev, eu, None, None),
                        tile(false, "●", "Step", (pi + 1).to_string(), "of 3", Some(dots(&[true, pi >= 1, pi >= 2], false).into_any_element()), None),
                        tile(false, "≡", "Threads", cores.to_string(), "", Some(bars(&vec![1.0; cores.min(12)], false).into_any_element()), None),
                        tile(false, "◆", "Preset", self.preset.label(), "", None, None),
                    ],
                }
            }
            Screen::Done(Outcome::Compressed { stats: s, output }) => {
                let secs = s.elapsed.as_secs_f64();
                let ratio = s.archive_bytes as f64 / s.input_bytes.max(1) as f64;
                let saved = 1.0 - ratio;
                let (big, side1) = if saved >= 0.0 {
                    ((saved * 100.0).round().to_string(), "smaller,".to_string())
                } else {
                    (format!("+{:.0}", -saved * 100.0), "bigger,".to_string())
                };
                let (tv, tu) = split(format!("{}/s", human((s.input_bytes as f64 / secs.max(0.001)) as u64)));
                let (sv, su) = split(human(s.dedup_bytes));
                let total = (s.blocks.iter().sum::<u64>()).max(1) as f32;
                let share = |c: Codec| s.blocks[c as usize] as f32 / total;
                let blk = |c: Codec| {
                    let v = share(c);
                    bars(&[v * 0.4, v * 0.7, v, v * 0.8, v * 0.5], false).into_any_element()
                };
                let (av, au) = split(human(s.archive_bytes));
                Dash {
                    title: "Yeeted".into(),
                    tags: vec![
                        pill_tab("reveal", "Reveal in Finder", true)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reveal(cx)))
                            .into_any_element(),
                        pill_tab("new", "New  ⌘N", false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset(cx)))
                            .into_any_element(),
                    ],
                    kicker: (human(s.input_bytes), format!("→ {}", human(s.archive_bytes))),
                    big: (big, "%".into()),
                    side: (side1, format!("in {}", fmt_secs(secs))),
                    gauge: Some(saved.clamp(0.0, 1.0) as f32),
                    wide: vec![
                        wide("↗", "Archive", &display_name(output), av, au, Some(arrow_button("w-reveal", false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reveal(cx))))),
                        wide("+", "Another", "one", "⌘N", "", Some(arrow_button("w-new", false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset(cx))))),
                    ],
                    tiles: vec![
                        tile(true, "↗", "Throughput", tv, tu, Some(meter(1.0, true).into_any_element()), None),
                        tile(false, "#", "Files", group(s.files as u64), "", None, None),
                        tile(false, "≈", "Dedup saved", sv, su, None, None),
                        tile(false, "◆", "zstd blocks", group(s.blocks[Codec::Zstd as usize]), "", Some(blk(Codec::Zstd)), None),
                        tile(false, "◇", "LZ4 blocks", group(s.blocks[Codec::Lz4 as usize]), "", Some(blk(Codec::Lz4)), None),
                        tile(false, "○", "Raw blocks", group(s.blocks[Codec::Raw as usize]), "", Some(blk(Codec::Raw)), None),
                    ],
                }
            }
            Screen::Done(Outcome::Extracted { stats: s, reveal }) => {
                let secs = s.elapsed.as_secs_f64();
                let (tv, tu) = split(format!("{}/s", human((s.bytes as f64 / secs.max(0.001)) as u64)));
                let (bv, bu) = split(fmt_secs(secs));
                let (sv, su) = split(human(s.bytes));
                Dash {
                    title: "Unyeeted".into(),
                    tags: vec![
                        pill_tab("reveal", "Reveal in Finder", true)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reveal(cx)))
                            .into_any_element(),
                        pill_tab("new", "New  ⌘N", false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset(cx)))
                            .into_any_element(),
                    ],
                    kicker: (group(s.entries as u64), "entries restored".into()),
                    big: (bv, bu),
                    side: (format!("{sv} {su}"), "all verified".into()),
                    gauge: Some(1.0),
                    wide: vec![
                        wide("↗", "Folder", &display_name(reveal), sv.clone(), su.clone(), Some(arrow_button("w-reveal", false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reveal(cx))))),
                        wide("+", "Another", "one", "⌘N", "", Some(arrow_button("w-new", false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset(cx))))),
                    ],
                    tiles: vec![
                        tile(true, "↗", "Throughput", tv, tu, Some(meter(1.0, true).into_any_element()), None),
                        tile(false, "#", "Entries", group(s.entries as u64), "", None, None),
                        tile(false, "≡", "Restored", sv, su, None, None),
                        tile(false, "✓", "Checksums", "100", "%", Some(dots(&[true; 5], false).into_any_element()), None),
                        tile(false, "○", "Overwrites", "0", "", Some(dots(&[false; 5], false).into_any_element()), None),
                        tile(false, "◆", "Threads", cores.to_string(), "", Some(bars(&vec![1.0; cores.min(12)], false).into_any_element()), None),
                    ],
                }
            }
            Screen::Failed { title, message } => Dash {
                title: title.clone(),
                tags: vec![
                    pill_tab("back", "Back  esc", true)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset(cx)))
                        .into_any_element(),
                ],
                kicker: ("error".into(), "details on the right".into()),
                big: ("oops".into(), String::new()),
                side: ("that one".into(), "didn't land".into()),
                gauge: None,
                wide: vec![],
                tiles: vec![
                    glass_card()
                        .flex_1()
                        .child(card_head(icon_chip("!", true), None))
                        .child(div().mt(px(14.)).text_size(px(13.5)).child("What went wrong"))
                        .child(div().flex_1())
                        .child(
                            div()
                                .p(px(14.))
                                .rounded(px(14.))
                                .bg(rgba(0x00000033))
                                .font_family(MONO)
                                .text_size(px(12.5))
                                .child(message.clone()),
                        ),
                ],
            },
        }
    }

    fn toggle_dedup(&mut self, cx: &mut Context<Self>) {
        if !self.is_running() {
            self.dedup = !self.dedup;
            cx.notify();
        }
    }

    fn reveal(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.reveal_target() {
            cx.reveal_path(&p);
        }
    }

    fn band(&self) -> impl IntoElement {
        let hints: &[(&'static str, &'static str)] = match &self.screen {
            Screen::Idle => &[("⌘O", "Open")],
            Screen::Running(_) => &[("esc", "Cancel")],
            Screen::Done(_) => &[("⌘R", "Reveal"), ("⌘N", "New")],
            Screen::Failed { .. } => &[("esc", "Back")],
        };
        div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .h(px(52.))
            .px(px(28.))
            .bg(band())
            .child(
                // The little notch, like a drawer handle.
                div()
                    .absolute()
                    .top(px(-9.))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w(px(76.))
                            .h(px(18.))
                            .rounded(px(9.))
                            .bg(band())
                            .flex()
                            .justify_center()
                            .pt(px(6.))
                            .child(div().w(px(18.)).h(px(2.)).rounded_full().bg(rgba(0xffffff4d))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(on_dark()).child(self.preset.label()))
                    .child(div().text_size(px(12.)).text_color(on_dark_2()).child(self.preset.hint())),
            )
            .child(div().flex().items_center().gap(px(14.)).children(hints.iter().map(|(k, label)| {
                div().flex().items_center().gap(px(6.)).text_size(px(12.)).text_color(on_dark_2()).child(kbd(k)).child(*label)
            })))
    }
}

/// Everything one screen shows, laid out the same way for every state.
struct Dash {
    title: SharedString,
    tags: Vec<AnyElement>,
    /// Small line over the big number: strong part, light part.
    kicker: (String, String),
    big: (String, String),
    /// Two short lines beside the big number.
    side: (String, String),
    gauge: Option<f32>,
    wide: Vec<Div>,
    tiles: Vec<Div>,
}

impl Render for YeetApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let heat = if self.is_running() { 1.0 } else { 0.0 };
        let d = self.dash(cx);
        let hero = div()
            .w(px(380.))
            .flex_none()
            .flex()
            .flex_col()
            .child(div().text_size(px(36.)).font_weight(FontWeight::MEDIUM).line_height(relative(1.1)).truncate().child(d.title))
            .child(div().flex().gap(px(6.)).mt(px(14.)).children(d.tags))
            .child(
                div()
                    .mt(px(34.))
                    .flex()
                    .items_end()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .gap(px(4.))
                                    .text_size(px(13.))
                                    .child(div().font_weight(FontWeight::MEDIUM).child(d.kicker.0))
                                    .child(div().text_color(ink_3()).child(d.kicker.1)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_end()
                                    .gap(px(8.))
                                    .child(value(d.big.0, d.big.1, 84., ink_3()))
                                    .child(
                                        div()
                                            .pb(px(6.))
                                            .flex()
                                            .flex_col()
                                            .text_size(px(10.5))
                                            .text_color(ink_3())
                                            .child(d.side.0)
                                            .child(d.side.1),
                                    ),
                            ),
                    )
                    .children(d.gauge.map(gauge)),
            )
            .when(!d.wide.is_empty(), |h| h.child(div().mt(px(26.)).flex().gap(px(10.)).children(d.wide)));

        let grid = if d.tiles.len() == 6 {
            let mut it = d.tiles.into_iter();
            let mut row = |n| div().flex().gap(px(10.)).h(px(188.)).children(it.by_ref().take(n).map(|t| t.flex_1().min_w_0()));
            div().flex_1().min_w_0().flex().flex_col().gap(px(10.)).child(row(3)).child(row(3))
        } else {
            div().flex_1().min_w_0().h(px(386.)).flex().children(d.tiles)
        };

        div()
            .id("root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(canvas_bg())
            .text_color(ink())
            .track_focus(&self.focus)
            .key_context("Yeet")
            .on_action(cx.listener(Self::on_cancel))
            .on_action(cx.listener(Self::on_reveal))
            .on_action(cx.listener(Self::on_new))
            .on_action(cx.listener(Self::on_open))
            .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(rgb(0xd9d9d9)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if !this.is_running() {
                    this.screen = Screen::Idle;
                }
                this.start(paths.paths().to_vec(), cx)
            }))
            .child(backdrop(heat))
            .child(self.top_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .gap(px(32.))
                    .px(px(28.))
                    .pb(px(14.))
                    .child(hero)
                    .child(grid),
            )
            .child(self.band())
    }
}

/// White card: chip + action on top, title, then a big value with a small visual.
fn tile(
    glass: bool,
    chip: &'static str,
    title: impl Into<SharedString>,
    v: impl Into<SharedString>,
    unit: impl Into<SharedString>,
    vis: Option<AnyElement>,
    action: Option<gpui::Stateful<Div>>,
) -> Div {
    let base = if glass { glass_card() } else { card() };
    let unit_color: Rgba = if glass { rgba(0xffffffb3) } else { ink_3() };
    let v: SharedString = v.into();
    let unit: SharedString = unit.into();
    let room = v.chars().count() + unit.chars().count() / 2 + if vis.is_some() { 5 } else { 0 };
    let size = match room {
        0..=7 => 32.,
        8..=10 => 26.,
        _ => 21.,
    };
    base.child(card_head(icon_chip(chip, glass), action))
        .child(div().mt(px(14.)).text_size(px(13.5)).truncate().child(title.into()))
        .child(div().flex_1())
        .child(
            div()
                .flex()
                .items_end()
                .justify_between()
                .gap(px(8.))
                .child(value(v, unit, size, unit_color).min_w_0().overflow_hidden())
                .children(vis.map(|v| div().flex_none().pb(px(4.)).child(v))),
        )
}

/// Wide card under the big number: two-line label left, value right.
fn wide(
    chip: &'static str,
    l1: &str,
    l2: &str,
    v: impl Into<SharedString>,
    unit: impl Into<SharedString>,
    action: Option<gpui::Stateful<Div>>,
) -> Div {
    card()
        .flex_1()
        .min_w_0()
        .h(px(132.))
        .child(card_head(icon_chip(chip, false), action))
        .child(div().flex_1())
        .child(
            div()
                .flex()
                .items_end()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .text_size(px(12.5))
                        .line_height(relative(1.15))
                        .child(div().child(l1.to_string()))
                        .child(div().text_color(ink_2()).truncate().child(l2.to_string())),
                )
                .child(value(v, unit, 24., ink_3()).flex_none()),
        )
}

fn cores() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

/// "737.0 MiB/s" -> ("737.0", "MiB/s")
fn split(s: String) -> (String, String) {
    match s.rsplit_once(' ') {
        Some((a, b)) => (a.to_string(), b.to_string()),
        None => (s, String::new()),
    }
}

// ---------- helpers ----------

fn display_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

fn fmt_secs(s: f64) -> String {
    if s < 1.0 {
        format!("{:.0} ms", s * 1000.0)
    } else if s < 60.0 {
        format!("{s:.1} s")
    } else {
        format!("{}m {:02}s", (s / 60.0) as u64, (s % 60.0) as u64)
    }
}

/// 66166 -> "66,166"
fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `dir/name`, or `dir/name 2`, `dir/name 3`, … if taken.
fn unique(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    (1..)
        .map(|i| {
            let name = if i == 1 { stem.to_string() } else { format!("{stem} {i}") };
            dir.join(if ext.is_empty() { name } else { format!("{name}.{ext}") })
        })
        .find(|p| !p.exists())
        .unwrap()
}

/// Archive goes next to the first input: `name.yeet`, or `Archive.yeet` for several inputs.
fn compress_target(paths: &[PathBuf]) -> PathBuf {
    let dir = paths[0].parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let stem = match paths {
        [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Archive".into()),
        _ => "Archive".into(),
    };
    unique(dir, &stem, "yeet")
}

/// A .yeet archive (by extension) or any zip (by content, so `.zip` and friends).
fn is_extractable(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("yeet")) || unzip::is_zip(p)
}

/// Never overwrite: if the archive holds one top-level item whose name is free,
/// extract next to the archive; otherwise into a fresh folder named after it.
/// Returns (destination, path to reveal afterwards).
fn extract_target(archive: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let dir = archive.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
    let tops: HashSet<PathBuf> = if unzip::is_zip(archive) {
        unzip::top_level(archive)?
    } else {
        let (index, _) = format::read_index(&File::open(archive)?)?;
        index
            .entries
            .iter()
            .filter_map(|e| {
                use std::os::unix::ffi::OsStrExt;
                match Path::new(std::ffi::OsStr::from_bytes(&e.path)).components().next() {
                    Some(Component::Normal(c)) => Some(PathBuf::from(c)),
                    _ => None,
                }
            })
            .collect()
    };
    if tops.len() == 1 {
        let top = dir.join(tops.into_iter().next().unwrap());
        if !top.exists() {
            return Ok((dir, top));
        }
    }
    let stem = archive.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "unyeeted".into());
    let dest = unique(&dir, &stem, "");
    Ok((dest.clone(), dest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn groups_thousands() {
        assert_eq!(group(0), "0");
        assert_eq!(group(999), "999");
        assert_eq!(group(1_000), "1,000");
        assert_eq!(group(66_166), "66,166");
        assert_eq!(group(1_363_148_800), "1,363,148,800");
    }

    #[test]
    fn compress_target_never_overwrites() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("photos");
        fs::create_dir(&dir).unwrap();
        assert_eq!(compress_target(&[dir.clone()]), tmp.path().join("photos.yeet"));
        fs::write(tmp.path().join("photos.yeet"), b"x").unwrap();
        assert_eq!(compress_target(&[dir.clone()]), tmp.path().join("photos 2.yeet"));
        let other = tmp.path().join("notes.txt");
        assert_eq!(compress_target(&[dir, other]), tmp.path().join("Archive.yeet"));
    }

    fn make_archive(tmp: &Path, inputs: &[&str]) -> PathBuf {
        let src = tmp.join("src");
        let mut paths = Vec::new();
        for name in inputs {
            let p = src.join(name);
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("a.txt"), b"hello").unwrap();
            paths.push(p);
        }
        let archive = tmp.join("stuff.yeet");
        compress::run(&CompressOptions {
            inputs: paths,
            output: archive.clone(),
            level: 3,
            fast: false,
            threads: 2,
            block_size: None,
            dedup: true,
            progress: None,
        })
        .unwrap();
        archive
    }

    #[test]
    fn extract_target_single_top_level_goes_next_to_archive() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = make_archive(tmp.path(), &["photos"]);
        let (dest, reveal) = extract_target(&archive).unwrap();
        assert_eq!(dest, tmp.path());
        assert_eq!(reveal, tmp.path().join("photos"));
        // If that name is taken, use a fresh folder instead of merging into it.
        fs::create_dir(tmp.path().join("photos")).unwrap();
        let (dest, reveal) = extract_target(&archive).unwrap();
        assert_eq!(dest, tmp.path().join("stuff"));
        assert_eq!(reveal, dest);
    }

    #[test]
    fn zips_are_extractable_and_get_a_safe_target() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("Backup.ZIP");
        let mut w = zip::ZipWriter::new(File::create(&archive).unwrap());
        w.start_file("sessions/a.json", zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(b"{}").unwrap();
        w.finish().unwrap();
        assert!(is_extractable(&archive));
        assert!(!is_extractable(&tmp.path().join("nope.txt")));
        let (dest, reveal) = extract_target(&archive).unwrap();
        assert_eq!((dest.as_path(), reveal.clone()), (tmp.path(), tmp.path().join("sessions")));
        fs::create_dir(tmp.path().join("sessions")).unwrap();
        assert_eq!(extract_target(&archive).unwrap().0, tmp.path().join("Backup"));
    }

    #[test]
    fn extract_target_many_top_level_gets_own_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = make_archive(tmp.path(), &["a", "b"]);
        fs::create_dir(tmp.path().join("stuff")).unwrap();
        let (dest, _) = extract_target(&archive).unwrap();
        assert_eq!(dest, tmp.path().join("stuff 2"));
    }
}
