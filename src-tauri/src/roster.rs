//! Team death counter: reads the raid panel of the game window.
//!  * a red ✕ on a cell = that member is down (counted once per time it appears);
//!  * a dimmed name = that member is far from you;
//!  * members are followed by the picture of their name, so swapping slots keeps the counts;
//!  * the "Tất Cả" tab header tells whether the panel is readable; if not, counting pauses.
//! Config options: `countDeaths`, `showNear` (both on by default) and `skip` (0-based columns to ignore).

use crate::capture::{self, Frame};
use crate::detect::{self, Gray, Template};
use crate::{monitor, Shared};
use base64::Engine;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter};

/// Window height the built-in templates were cut at.
const REF_H: f32 = 1080.0;
const X_PNG: &[u8] = include_bytes!("../assets/roster-x.png");
const TAB_PNG: &[u8] = include_bytes!("../assets/roster-tab.png");
const X_THRESHOLD: f32 = 0.62;
const TAB_THRESHOLD: f32 = 0.65;
/// 95th percentile brightness of the name text: white = near, greyed = far.
const NEAR_LUMA: f32 = 228.0;
/// Same name scores 0.82+, different names up to 0.62 (measured on game screenshots).
const SAME_NAME: f32 = 0.72;
const SIG_W: usize = 48;
const SIG_H: usize = 18;

pub fn default_config() -> Value {
    json!({ "rect": { "x": 0.0526, "y": 0.0509, "width": 0.2245, "height": 0.3111 }, "rows": 6, "cols": 5 })
}

#[derive(Clone)]
struct Member {
    sig: Vec<f32>,
    img: String,
    deaths: Vec<u64>,
    dead: bool,
    dead_ticks: u32,
    alive_ticks: u32,
    near: bool,
    slot: Option<usize>,
}

#[derive(Default)]
pub struct Tracker {
    members: Vec<Member>,
    /// slot -> member index
    slots: Vec<Option<usize>>,
    mismatch: Vec<u32>,
    started_at: u64,
    visible: bool,
    hidden_ticks: u32,
    hidden_since: Option<u64>,
    paused_ms: u64,
}

struct Templates {
    x: Template,
    tab: Template,
}

impl Templates {
    fn load() -> Templates {
        Templates { x: Template::from_png(X_PNG).expect("roster-x"), tab: Template::from_png(TAB_PNG).expect("roster-tab") }
    }
}

fn grid(cfg: &Value, f: &Frame) -> (f32, f32, f32, f32, usize, usize) {
    let d = default_config();
    let c = if cfg["rect"].is_object() { cfg } else { &d };
    let n = |k: &str| c["rect"][k].as_f64().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
    let rows = c["rows"].as_u64().unwrap_or(6).clamp(1, 12) as usize;
    let cols = c["cols"].as_u64().unwrap_or(5).clamp(1, 12) as usize;
    let (fw, fh) = (f.w as f32, f.h as f32);
    (n("x") * fw, n("y") * fh, n("width") * fw / cols as f32, n("height") * fh / rows as f32, rows, cols)
}

/// An option that is on unless switched off.
fn enabled(cfg: &Value, key: &str) -> bool {
    cfg[key].as_bool().unwrap_or(true)
}

fn skipped(cfg: &Value, col: usize) -> bool {
    cfg["skip"].as_array().is_some_and(|a| a.iter().any(|v| v.as_u64() == Some(col as u64)))
}

fn luma(f: &Frame, x: usize, y: usize) -> f32 {
    let i = (y.min(f.h as usize - 1) * f.w as usize + x.min(f.w as usize - 1)) * 4;
    0.299 * f.rgba[i] as f32 + 0.587 * f.rgba[i + 1] as f32 + 0.114 * f.rgba[i + 2] as f32
}

/// Name area of a cell, in frame pixels.
fn name_rect(cx: f32, cy: f32, cw: f32, ch: f32) -> (usize, usize, usize, usize) {
    ((cx + cw * 0.03) as usize, (cy + ch * 0.50) as usize, (cw * 0.66) as usize, (ch * 0.37) as usize)
}

/// Thin bright strokes only (pixel minus local mean), normalised. None = empty cell.
fn signature(f: &Frame, r: (usize, usize, usize, usize)) -> Option<Vec<f32>> {
    let g = Gray::from_frame_region(f, r.0, r.1, r.2, r.3).resize(SIG_W, SIG_H);
    let mut v = vec![0f32; SIG_W * SIG_H];
    for y in 0..SIG_H {
        for x in 0..SIG_W {
            let (mut s, mut n) = (0f32, 0f32);
            for yy in y.saturating_sub(3)..(y + 4).min(SIG_H) {
                for xx in x.saturating_sub(3)..(x + 4).min(SIG_W) {
                    s += g.d[yy * SIG_W + xx];
                    n += 1.0;
                }
            }
            v[y * SIG_W + x] = (g.d[y * SIG_W + x] - s / n).max(0.0);
        }
    }
    let mean = v.iter().sum::<f32>() / v.len() as f32;
    v.iter_mut().for_each(|a| *a -= mean);
    let norm = v.iter().map(|a| a * a).sum::<f32>().sqrt();
    if norm < 120.0 {
        return None;
    }
    v.iter_mut().for_each(|a| *a /= norm);
    Some(v)
}

/// Correlation of two signatures, allowing a shift of up to 2 px.
fn similarity(a: &[f32], b: &[f32]) -> f32 {
    let mut best = -1f32;
    for dy in -2i32..=2 {
        for dx in -2i32..=2 {
            let mut s = 0f32;
            for y in 0..SIG_H as i32 {
                let yy = y + dy;
                if yy < 0 || yy >= SIG_H as i32 {
                    continue;
                }
                for x in 0..SIG_W as i32 {
                    let xx = x + dx;
                    if xx >= 0 && xx < SIG_W as i32 {
                        s += a[(y * SIG_W as i32 + x) as usize] * b[(yy * SIG_W as i32 + xx) as usize];
                    }
                }
            }
            best = best.max(s);
        }
    }
    best
}

fn text_brightness(f: &Frame, r: (usize, usize, usize, usize)) -> f32 {
    let mut v = Vec::with_capacity(r.2 * r.3);
    for y in r.1..r.1 + r.3 {
        for x in r.0..r.0 + r.2 {
            v.push(luma(f, x, y));
        }
    }
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() * 95 / 100]
}

fn name_picture(f: &Frame, r: (usize, usize, usize, usize)) -> String {
    let Some(src) = image::RgbaImage::from_raw(f.w, f.h, f.rgba.clone()) else { return String::new() };
    let crop = image::imageops::crop_imm(&src, r.0 as u32, r.1 as u32, r.2 as u32, r.3 as u32).to_image();
    let mut buf = std::io::Cursor::new(Vec::new());
    if crop.write_to(&mut buf, image::ImageFormat::Png).is_err() {
        return String::new();
    }
    format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(buf.into_inner()))
}

fn x_score(gray: &Gray, t: &Templates, scale: f32, cx: f32, cy: f32, cw: f32, ch: f32) -> f32 {
    let reg = ((cx + cw * 0.62) as usize, (cy + ch * 0.32) as usize, (cw * 0.34) as usize, (ch * 0.56) as usize);
    detect::search(gray, reg, &t.x, &[scale]).map_or(0.0, |h| h.score)
}

/// Find the "Tất Cả" tab label in the top-left corner (selected or not): (score, x, y).
/// Independent of the marked grid, so a badly drawn box cannot hide the panel.
fn find_tab(f: &Frame, t: &Templates) -> (f32, usize, usize) {
    let s = f.h as f32 / REF_H;
    let reg = (0, 0, ((560.0 * s) as usize).min(f.w as usize), ((130.0 * s) as usize).min(f.h as usize));
    let gray = Gray::from_frame_region(f, reg.0, reg.1, reg.2, reg.3);
    detect::search(&gray, reg, &t.tab, &[s * 0.95, s, s * 1.05]).map_or((0.0, 0, 0), |h| (h.score, h.x, h.y))
}

/// Place the grid under the tab bar. Cell pitch depends on the layout: wide cells with 1-2 columns.
pub fn auto_align(f: &Frame, rows: u64, cols: u64) -> Result<Value, String> {
    let (score, x, y) = find_tab(f, &Templates::load());
    if score < TAB_THRESHOLD {
        return Err("Không thấy chữ “Tất Cả” — hãy mở khung đội rồi thử lại".into());
    }
    let s = f.h as f32 / REF_H;
    let (rows, cols) = (rows.clamp(1, 12), cols.clamp(1, 12));
    let pitch_x = if cols <= 2 { 111.0 } else { 86.2 };
    let (gx, gy) = (x as f32 - 204.0 * s, y as f32 + 34.0 * s);
    Ok(json!({
        "rect": { "x": gx.max(0.0) / f.w as f32, "y": gy / f.h as f32,
                  "width": pitch_x * s * cols as f32 / f.w as f32, "height": 56.0 * s * rows as f32 / f.h as f32 },
        "rows": rows, "cols": cols
    }))
}

/// Red pixels on the ✕ spot, so that a grey cross-like pattern is not counted.
fn has_red(f: &Frame, cx: f32, cy: f32, cw: f32, ch: f32) -> bool {
    let mut n = 0;
    for y in (cy + ch * 0.35) as usize..((cy + ch * 0.85) as usize).min(f.h as usize) {
        for x in (cx + cw * 0.65) as usize..((cx + cw * 0.95) as usize).min(f.w as usize) {
            let i = (y * f.w as usize + x) * 4;
            let (r, g, b) = (f.rgba[i] as i32, f.rgba[i + 1] as i32, f.rgba[i + 2] as i32);
            // the mark is dull red on a darkened cell
            if r > 70 && r - g > 35 && r - b > 25 {
                n += 1;
            }
        }
    }
    n as f32 >= 30.0 * (f.h as f32 / REF_H).powi(2)
}

impl Tracker {
    fn new(now: u64) -> Tracker {
        Tracker { started_at: now, ..Default::default() }
    }

    /// Process one frame. Returns log lines for new events.
    fn tick(&mut self, cfg: &Value, f: &Frame, t: &Templates, now: u64, dt: u64) -> Vec<String> {
        let mut logs = vec![];
        let (gx, gy, cw, ch, rows, cols) = grid(cfg, f);
        let visible = find_tab(f, t).0 >= TAB_THRESHOLD;
        if !visible {
            self.hidden_ticks += 1;
            // the header is gone: freeze at once, warn only if it stays gone
            if self.hidden_ticks == 8 {
                self.visible = false;
                self.hidden_since = Some(now);
                logs.push("Không thấy khung đội (tab Tất Cả) — tạm dừng đếm".into());
            }
            if !self.visible {
                self.paused_ms += dt;
            }
            return logs;
        }
        self.hidden_ticks = 0;
        if let Some(since) = self.hidden_since.take() {
            logs.push(format!("Đã thấy lại khung đội, mất {} giây", (now.saturating_sub(since)) / 1000));
        }
        self.visible = true;

        let n = rows * cols;
        if self.slots.len() != n {
            self.slots = vec![None; n];
            self.mismatch = vec![0; n];
            self.members.iter_mut().for_each(|m| m.slot = None);
        }
        let scale = f.h as f32 / REF_H;
        let gray = Gray::from_frame_region(f, gx as usize, gy as usize, (cw * cols as f32) as usize + 1, (ch * rows as f32) as usize + 1);

        // columns the user does not follow: forget who sat there
        for i in (0..n).filter(|i| skipped(cfg, i % cols)) {
            if let Some(old) = self.slots[i].take() {
                self.members[old].slot = None;
            }
            self.mismatch[i] = 0;
        }
        let sigs: Vec<Option<Vec<f32>>> = (0..n)
            .map(|i| if skipped(cfg, i % cols) { None } else { signature(f, name_rect(gx + (i % cols) as f32 * cw, gy + (i / cols) as f32 * ch, cw, ch)) })
            .collect();

        for i in (0..n).filter(|i| !skipped(cfg, i % cols)) {
            let (cx, cy) = (gx + (i % cols) as f32 * cw, gy + (i / cols) as f32 * ch);
            let nr = name_rect(cx, cy, cw, ch);
            let down = has_red(f, cx, cy, cw, ch) && x_score(&gray, t, scale, cx, cy, cw, ch) >= X_THRESHOLD;

            // who is in this slot?
            if let Some(sig) = &sigs[i] {
                let same = self.slots[i].is_some_and(|m| similarity(&self.members[m].sig, sig) >= SAME_NAME);
                if same {
                    self.mismatch[i] = 0;
                } else {
                    self.mismatch[i] += 1;
                    if self.slots[i].is_none() && self.mismatch[i] >= 2 || self.mismatch[i] >= 6 {
                        let best = self
                            .members
                            .iter()
                            .enumerate()
                            // someone still visibly sitting in another slot cannot also be here
                            .filter(|(k, m)| {
                                !m.slot.is_some_and(|s| {
                                    s != i && sigs[s].as_ref().is_some_and(|o| similarity(&self.members[*k].sig, o) >= SAME_NAME)
                                })
                            })
                            .map(|(k, m)| (k, similarity(&m.sig, sig)))
                            .max_by(|a, b| a.1.total_cmp(&b.1))
                            .filter(|(_, s)| *s >= SAME_NAME)
                            .map(|(k, _)| k);
                        // a ✕ cell with an unreadable name must not create a new person or hit the previous one
                        if best.is_none() && down && self.slots[i].is_some() {
                            continue;
                        }
                        let who = best.unwrap_or_else(|| {
                            self.members.push(Member {
                                sig: sig.clone(),
                                img: name_picture(f, nr),
                                deaths: vec![],
                                dead: false,
                                dead_ticks: 0,
                                alive_ticks: 0,
                                near: true,
                                slot: None,
                            });
                            self.members.len() - 1
                        });
                        for (s, m) in self.slots.iter_mut().enumerate() {
                            if s != i && *m == Some(who) {
                                *m = None;
                            }
                        }
                        if let Some(old) = self.slots[i] {
                            self.members[old].slot = None;
                        }
                        self.slots[i] = Some(who);
                        self.members[who].slot = Some(i);
                        self.mismatch[i] = 0;
                    }
                }
            }

            let Some(who) = self.slots[i] else { continue };
            // do not attribute anything while the slot is being re-identified
            if self.mismatch[i] > 0 {
                continue;
            }
            let m = &mut self.members[who];
            if !down {
                m.near = text_brightness(f, nr) >= NEAR_LUMA;
            }
            if down {
                m.dead_ticks += 1;
                m.alive_ticks = 0;
                if !m.dead && m.dead_ticks >= 2 {
                    m.dead = true;
                    // the state is tracked even when not counting, so switching it on mid-death adds nothing
                    if enabled(cfg, "countDeaths") {
                        m.deaths.push(now);
                        logs.push(format!("Ô {}-{} bị hạ (lần {})", i / cols + 1, i % cols + 1, m.deaths.len()));
                    }
                }
            } else {
                m.alive_ticks += 1;
                m.dead_ticks = 0;
                if m.alive_ticks >= 8 {
                    m.dead = false;
                }
            }
        }
        logs
    }

    fn json(&self, running: bool) -> Value {
        let members: Vec<Value> = self
            .members
            .iter()
            .enumerate()
            .map(|(id, m)| {
                json!({ "id": id, "img": m.img, "deaths": m.deaths.len(), "times": m.deaths, "dead": m.dead,
                        "near": m.near, "slot": m.slot })
            })
            .collect();
        let here = self.members.iter().filter(|m| m.slot.is_some());
        json!({
            "running": running, "visible": self.visible, "startedAt": self.started_at, "pausedMs": self.paused_ms,
            "total": here.clone().count(), "near": here.filter(|m| m.near).count(),
            "deaths": self.members.iter().map(|m| m.deaths.len()).sum::<usize>(),
            "members": members,
        })
    }
}

static TRACKER: Mutex<Option<Tracker>> = Mutex::new(None);
static STOP: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

pub fn running() -> bool {
    STOP.lock().is_some()
}

pub fn state(cfg: &Value) -> Value {
    let r = running();
    let mut v = TRACKER.lock().as_ref().map_or(json!({ "running": r, "members": [] }), |t| t.json(r));
    v["countDeaths"] = json!(enabled(cfg, "countDeaths"));
    v["showNear"] = json!(enabled(cfg, "showNear"));
    v
}

pub fn stop(app: &AppHandle, sh: &Shared) {
    if let Some(f) = STOP.lock().take() {
        f.store(true, Ordering::Relaxed);
    }
    let cfg = sh.cfg.lock()["roster"].clone();
    let _ = app.emit("roster-state", state(&cfg));
}

/// Start a new run (counts start from zero).
pub fn start(app: AppHandle, sh: Arc<Shared>) -> Result<(), String> {
    let target = sh.cfg.lock()["target"].clone();
    if target.is_null() {
        return Err("Chưa chọn cửa sổ game (trang Thiết lập game)".into());
    }
    let opts = sh.cfg.lock()["roster"].clone();
    if !enabled(&opts, "countDeaths") && !enabled(&opts, "showNear") {
        return Err("Hãy bật “Đếm chết” hoặc “Đồng đội gần/xa” trước".into());
    }
    stop(&app, &sh);
    let flag = Arc::new(AtomicBool::new(false));
    *STOP.lock() = Some(flag.clone());
    *TRACKER.lock() = Some(Tracker::new(monitor::now_ms()));
    std::thread::spawn(move || {
        let t = Templates::load();
        let mut last = monitor::now_ms();
        let mut last_emit = 0u64;
        let mut was_visible = false;
        while !flag.load(Ordering::Relaxed) {
            let now = monitor::now_ms();
            let dt = now.saturating_sub(last);
            last = now;
            let s = |k: &str| target.get(k).and_then(|x| x.as_str()).unwrap_or("");
            let frame = capture::find_target(s("processName"), s("windowTitle"), s("className"))
                .and_then(|w| capture::capture(&w.id).ok());
            let cfg = sh.cfg.lock()["roster"].clone();
            let mut logs = vec![];
            let mut visible = false;
            {
                let mut g = TRACKER.lock();
                if let Some(tr) = g.as_mut() {
                    match &frame {
                        Some(f) => logs = tr.tick(&cfg, f, &t, now, dt),
                        None => {
                            tr.visible = false;
                            tr.paused_ms += dt;
                        }
                    }
                    visible = tr.visible;
                }
            }
            if was_visible && !visible {
                let settings = sh.cfg.lock()["settings"]["sound"].clone();
                let volume = settings["volume"].as_f64().unwrap_or(0.45) as f32;
                monitor::play_source(&sh, &settings["triggerSource"], volume);
            }
            was_visible = visible;
            for l in logs {
                let _ = app.emit("buff-assistant-execution-log", l);
            }
            if now.saturating_sub(last_emit) >= 500 {
                last_emit = now;
                let _ = app.emit("roster-state", state(&cfg));
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(p: &str) -> Frame {
        let i = image::open(p).unwrap().to_rgba8();
        Frame { w: i.width(), h: i.height(), rgba: i.into_raw() }
    }

    /// Save what the app sees of the configured game window: MF_CFG=<config-v1.json> MF_OUT=<png>
    #[test]
    #[ignore]
    fn shot() {
        unsafe {
            use windows::Win32::UI::HiDpi::*;
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let cfg: Value = serde_json::from_str(&std::fs::read_to_string(std::env::var("MF_CFG").unwrap()).unwrap()).unwrap();
        let s = |k: &str| cfg["target"][k].as_str().unwrap_or("").to_string();
        let w = capture::find_target(&s("processName"), &s("windowTitle"), &s("className")).expect("game window");
        let f = capture::capture(&w.id).unwrap();
        println!("size {}x{} roster={}", f.w, f.h, cfg["roster"]);
        image::RgbaImage::from_raw(f.w, f.h, f.rgba).unwrap().save(std::env::var("MF_OUT").unwrap()).unwrap();
    }

    /// Replay saved 1920x1080 frames: MF_FRAMES="a.png;b.png" cargo test roster -- --ignored --nocapture
    #[test]
    #[ignore]
    fn replay() {
        let t = Templates::load();
        let mut tr = Tracker::new(0);
        let cfg = std::env::var("MF_CFG")
            .ok()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .map(|v| v["roster"].clone())
            .filter(|v| v.is_object())
            .unwrap_or_else(default_config);
        let mut now = 0;
        for p in std::env::var("MF_FRAMES").expect("MF_FRAMES").split(';') {
            let f = load(p);
            let cfg = match std::env::var("MF_AUTO") {
                Ok(v) => {
                    let (r, c) = v.split_once(',').unwrap();
                    auto_align(&f, r.parse().unwrap(), c.parse().unwrap()).unwrap()
                }
                Err(_) => cfg.clone(),
            };
            println!("cfg={cfg}");
            let mut cfg = cfg;
            if let Ok(v) = std::env::var("MF_SKIP") {
                cfg["skip"] = serde_json::from_str(&v).unwrap();
            }
            let (gx, gy, cw, ch, rows, cols) = grid(&cfg, &f);
            println!("== {p}  tab={:.2}", find_tab(&f, &t).0);
            for _ in 0..10 {
                now += 200;
                tr.tick(&cfg, &f, &t, now, 200);
            }
            let gray = Gray::from_frame(&f);
            for i in 0..rows * cols {
                let (cx, cy) = (gx + (i % cols) as f32 * cw, gy + (i / cols) as f32 * ch);
                print!(
                    "{}:{}{:.0}/x{:.2}{} ",
                    i,
                    tr.slots.get(i).copied().flatten().map_or("-".into(), |m| m.to_string() + " "),
                    text_brightness(&f, name_rect(cx, cy, cw, ch)),
                    x_score(&gray, &t, 1.0, cx, cy, cw, ch),
                    if has_red(&f, cx, cy, cw, ch) { "R" } else { "" }
                );
                if i % cols == cols - 1 {
                    println!();
                }
            }
            println!("empty sig: {:?}", (0..rows * cols).filter(|i| signature(&f, name_rect(gx + (i % cols) as f32 * cw, gy + (i / cols) as f32 * ch, cw, ch)).is_none()).collect::<Vec<_>>());
            println!("members={} deaths={:?}", tr.members.len(), tr.members.iter().map(|m| m.deaths.len()).collect::<Vec<_>>());
        }
    }
}
