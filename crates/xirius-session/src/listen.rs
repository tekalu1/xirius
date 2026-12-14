//! `mix.listen` (AI-004, AI-013): what a stretch of the song sounds like, as numbers. The
//! stretch is rendered offline the way an export is, and nothing is written: the answer is the
//! peak, the RMS, the loudness, the stereo width, the same for each bar, and the spectrum.
//!
//! - The same song and the same range give the same numbers: the render is offline (ENG-030),
//!   and the analysis keeps no state and adds up in a fixed order.
//! - Levels are dBFS of the plain RMS over both channels, as the export reports them (a sine at
//!   full scale is -3 dBFS). A band of the spectrum is the part of that power in the band, so
//!   the bands add up to the whole.
//! - Silence has no level: those values are `null`.

use std::f64::consts::PI;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use xirius_core::id::TrackId;
use xirius_core::model::{Project, TrackKind};
use xirius_core::{Args, CmdError, CmdResult, ExtContext, Output};
use xirius_plugins::Catalog;

use crate::build::Builder;
use crate::export::{self, resolve_range};
use crate::graph::Select;
use crate::tempo::TempoMap;

/// Commands answered here (through [`crate::ext::SessionExt`]).
pub const NAMES: [&str; 4] = [
    "mix.listen",
    "mix.preview.base",
    "mix.preview.draft",
    "mix.preview.stop",
];

/// The nominal centres of the third-octave bands (IEC 61260); every third one is an octave's.
const THIRDS: [f64; 30] = [
    25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0, 500.0,
    630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0, 8000.0,
    10000.0, 12500.0, 16000.0, 20000.0,
];

/// The index of 1 kHz in [`THIRDS`]: the exact centres are 1 kHz times powers of 2^(1/3).
const KHZ: i32 = 16;

fn measure(
    cx: &ExtContext<'_>,
    p: &Project,
    catalog: Option<Arc<Catalog>>,
    args: &Args,
    progress: Option<&export::Progress>,
    cache: bool,
) -> CmdResult<(Output, Vec<u8>)> {
    let range = crate::commands::options(p, cx.dir, args)?.range;
    let (a, b) = resolve_range(p, &range).map_err(|e| CmdError::invalid(e.0))?;
    let (select, target) = match args.opt_id::<TrackId>("track")? {
        None => (Select::All, json!({ "kind": "master" })),
        Some(id) => {
            let t = p
                .tracks
                .get(&id)
                .ok_or_else(|| CmdError::not_found(format!("トラック {id} が見つかりません")))?;
            let (select, kind) = match t.kind {
                TrackKind::Master => (Select::All, "master"),
                TrackKind::Bus => (Select::Bus(id), "bus"),
                _ => (Select::Track(id), "track"),
            };
            (
                select,
                json!({ "kind": kind, "id": id.to_string(), "name": t.name }),
            )
        }
    };
    let thirds = args.opt_str("bands") == Some("third");
    let search = args.opt_str("param-search");
    let (out, matches) = render_range(p, cx.dir, catalog, select, (a, b), search, progress)?;
    let heard = analyse(p, &out, p.settings.sample_rate, a, b, thirds);
    let tm = p.time_map();
    let mut data = heard.to_json();
    if search.is_some() {
        data["parameters"] = Value::Array(matches);
    }
    if args.flag("bar-spectrum") {
        let tmap = TempoMap::from_project(p);
        let rate = f64::from(heard.rate);
        let start = tmap.frame_at(a, rate);
        let frame = |tick| ((tmap.frame_at(tick, rate) - start) as usize).min(out.left.len());
        for (i, bar) in heard.bars.iter().enumerate() {
            let span = frame(bar.from_tick)..frame(bar.to_tick);
            let (_, summary) =
                spectral_power(&out.left[span.clone()], &out.right[span], heard.rate);
            data["bars"][i]["spectrum"] = json!({
                "centroid_hz": summary.centroid,
                "low_pct": summary.pct(0),
                "mid_pct": summary.pct(1),
                "high_pct": summary.pct(2),
            });
        }
    }
    data["target"] = target;
    data["range"] = json!({
        "from": tm.format(a),
        "to": tm.format(b),
        "from_tick": a,
        "to_tick": b,
    });
    let s = &heard.whole;
    let db = |x: Option<f64>, unit: &str| x.map_or("—".to_string(), |v| format!("{v:.1} {unit}"));
    let message = format!(
        "{}〜{}（{:.2} 秒）: peak {} / rms {} / {} / {} / 相関 {}",
        tm.format(a),
        tm.format(b),
        heard.frames as f64 / f64::from(heard.rate),
        db(s.peak_db, "dBFS"),
        db(s.rms_db, "dBFS"),
        db(s.lufs, "LUFS"),
        db(heard.true_peak_db, "dBTP"),
        s.correlation.map_or("—".to_string(), |c| format!("{c:.2}")),
    );
    let mut wav = vec![];
    if progress.is_some() {
        data["revision"] = json!(revision(p));
        data["signal"] = json!(s.peak_db.is_some());
        data["rendered"] = json!(true);
        data["readiness"] = json!("unknown");
        data["devices"]=json!(p.tracks.values().filter(|t|args.opt_str("track").is_none_or(|id|id==t.id.to_string())).flat_map(|t|t.inserts.iter().map(move |i|json!({"track":t.id,"plugin":i.id,"uid":i.uid,"params":i.params,"bypass":i.bypass,"deactivated":i.deactivated}))).collect::<Vec<_>>());
        if args.flag("expect") && s.peak_db.is_none() {
            data["warnings"]
                .as_array_mut()
                .unwrap()
                .push(json!("expected_signal_missing"));
        }
        if args.flag("svg") {
            data["svg"] = json!(plot(
                p,
                args,
                (a, b),
                &out,
                cx.audition
                    .map(|(base, draft)| (base.as_ref(), draft.as_ref()))
            ));
        }
        if args.flag("audio") || cache {
            wav = encode(&out, heard.rate).map_err(|e| CmdError::conflict(e.to_string()))?;
            if args.flag("audio") {
                use base64::Engine;
                data["wav_base64"] = json!(base64::engine::general_purpose::STANDARD.encode(&wav));
            }
        }
    }
    Ok((Output::with(message, data), wav))
}

use xirius_core::commands::audition::{check, revision};

pub(crate) struct Pair {
    created: std::time::Instant,
    versions: [String; 2],
    audio: [Vec<u8>; 2],
}
impl Pair {
    pub fn file(&self, cx: &ExtContext<'_>, draft: bool) -> CmdResult<tempfile::NamedTempFile> {
        use std::io::Write;
        if self.created.elapsed().as_secs() >= 900
            || !cx
                .audition
                .is_some_and(|(b, d)| self.versions == [revision(b), revision(d)])
        {
            return Err(CmdError::conflict(
                "比較結果が古くなりました。再試聴してください",
            ));
        }
        let mut f = tempfile::Builder::new()
            .suffix(".wav")
            .tempfile()
            .map_err(|e| CmdError::conflict(e.to_string()))?;
        f.write_all(&self.audio[usize::from(draft)])
            .map_err(|e| CmdError::conflict(e.to_string()))?;
        Ok(f)
    }
}

pub(crate) fn run(
    cx: &ExtContext<'_>,
    catalog: Option<Arc<Catalog>>,
    args: &Args,
    pair: &mut Option<Pair>,
) -> CmdResult<Output> {
    let compare = args.flag("compare");
    let mut projects = vec![];
    let mut versions = Default::default();
    if compare {
        let (b, d) = cx
            .audition
            .ok_or_else(|| CmdError::conflict("比較には作業コピーが必要です"))?;
        versions = [revision(b), revision(d)];
        if args.opt_str("base").is_some_and(|v| v != versions[0]) {
            return Err(CmdError::conflict("原曲の版が違います"));
        }
        check(d, args)?;
        projects.extend([("base", b), ("draft", d)]);
    } else {
        if args.has("base") {
            return Err(CmdError::invalid("base には compare が必要です"));
        }
        let p = if cx.author.is_ai() {
            cx.audition.map_or(cx.project, |(_, d)| d)
        } else {
            cx.project
        };
        check(p, args)?;
        projects.push(("current", p));
    }
    let tracks = args.ids::<TrackId>("tracks")?;
    if args.has("tracks") && (tracks.is_empty() || args.has("track") || tracks.len() > 32) {
        return Err(CmdError::invalid(
            "tracks には 1〜32 トラックを指定してください（track と併用不可）",
        ));
    }
    let extended = compare
        || cx.audition.is_some()
        || !tracks.is_empty()
        || ["audio", "svg", "timeout", "expect", "revision"]
            .iter()
            .any(|k| args.has(k));
    let progress =
        extended.then(|| export::Progress::audition(args.opt_i64("timeout").unwrap_or(180) as u64));
    let mut targets = vec![];
    if tracks.is_empty() {
        targets.push(args.clone())
    }
    for id in tracks {
        let mut a = args.clone();
        a.0.insert("track".into(), json!(id));
        targets.push(a);
    }
    let mut rows = vec![];
    let mut audio = [vec![], vec![]];
    let mut bytes = 0;
    let mut span = None;
    for (i, (source, p)) in projects.into_iter().enumerate() {
        for (j, target) in targets.iter().enumerate() {
            let (mut out, wav) = measure(
                cx,
                p,
                catalog.clone(),
                target,
                progress.as_ref(),
                compare && j == 0,
            )?;
            if progress.as_ref().is_some_and(export::Progress::timed_out) {
                return Err(CmdError::conflict("試聴が時間切れになりました"));
            }
            if !compare && targets.len() == 1 {
                return Ok(out);
            }
            let key = json!([
                out.data["range"],
                out.data["sample_rate"],
                out.data["frames"]
            ]);
            if span.replace(key.clone()).is_some_and(|v| v != key) {
                return Err(CmdError::conflict("同じ時間範囲を指定してください"));
            }
            bytes += wav.len();
            if bytes > 40 * 1024 * 1024 {
                return Err(CmdError::range("試聴範囲を短くしてください"));
            }
            if compare && j == 0 {
                audio[i] = wav
            }
            out.data["source"] = json!(source);
            rows.push(out.data);
        }
    }
    if compare {
        *pair = Some(Pair {
            created: std::time::Instant::now(),
            versions,
            audio,
        });
    }
    Ok(Output::with(
        "試聴結果",
        json!({"renders":rows,"preview_first_target":compare}),
    ))
}
fn encode(out: &export::Rendered, rate: u32) -> Result<Vec<u8>, hound::Error> {
    let mut bytes = vec![];
    let mut writer = hound::WavWriter::new(
        std::io::Cursor::new(&mut bytes),
        hound::WavSpec {
            channels: 2,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )?;
    for (&l, &r) in out.left.iter().zip(&out.right) {
        writer.write_sample(l)?;
        writer.write_sample(r)?
    }
    writer.finalize()?;
    Ok(bytes)
}

fn plot(
    p: &Project,
    args: &Args,
    (a, b): (i64, i64),
    out: &export::Rendered,
    pair: Option<(&Project, &Project)>,
) -> String {
    use std::fmt::Write;
    let target = args.opt_id::<TrackId>("track").ok().flatten();
    let label = target
        .and_then(|id| p.tracks.get(&id))
        .map_or_else(
            || "Master".to_owned(),
            |t| {
                format!(
                    "{}  {}",
                    t.id,
                    t.name
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(24)
                        .collect::<String>()
                )
            },
        )
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let (source, other) = match pair {
        Some((base, draft)) if args.flag("compare") && std::ptr::eq(p, base) => {
            ("A 原曲", Some(draft))
        }
        Some((base, _)) if args.flag("compare") => ("B 案", Some(base)),
        _ => ("Current", None),
    };
    let tm = TempoMap::from_project(p);
    let meter = p.time_map();
    let rate = f64::from(p.settings.sample_rate);
    let x = |t: i64| {
        84. + 1080. * (tm.frame_at(t.clamp(a, b), rate) - tm.frame_at(a, rate)) as f64
            / out.left.len() as f64
    };
    let mut reference = std::collections::HashMap::new();
    let mut notes = vec![];
    let mut low = 127;
    let mut high = 0;
    for song in other.into_iter().chain([p]) {
        for t in song
            .tracks
            .values()
            .filter(|t| target.is_none_or(|id| t.id == id))
        {
            for c in &t.clips {
                for n in c.notes() {
                    let start = c.start + n.start;
                    let end = start + n.length;
                    if start >= b || end <= a {
                        continue;
                    }
                    low = low.min(n.pitch);
                    high = high.max(n.pitch);
                    let row = (t.id, start, end, n.pitch, n.velocity);
                    if std::ptr::eq(p, song) {
                        notes.push((row, other.is_some() && reference.get(&n.id) != Some(&row)));
                    } else {
                        reference.insert(n.id, row);
                    }
                }
            }
        }
    }
    if high < low {
        (low, high) = (48, 72);
    }
    low = low.saturating_sub(4);
    high = (high + 4).min(127);
    let step = 276. / f64::from(high - low + 1);
    let y = |pitch| 88. + f64::from(high - pitch) * step;
    use xirius_design::{Color, GridLine, GridTier, Surface, Theme, TrackColor};
    let theme = Theme::Dark;
    let face = Surface::Paper.strong_text().resolve(theme);
    let css = |color: Color| format!("#{:06x}", color.to_rgb_u32());
    let grid = |tier| css(GridLine::color(tier, theme).over(face.surface));
    let background = css(face.surface);
    let text = css(face.ink);
    let row_line = grid(GridTier::Sub);
    let bar_line = grid(GridTier::Bar);
    let beat_line = grid(GridTier::Beat);
    let palette = (0..TrackColor::COUNT)
        .map(|i| css(TrackColor::new(i).content(theme)))
        .collect::<Vec<_>>();
    let [accent, wave, key] = [&palette[10], &palette[3], &palette[13]];
    let mut s = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1200 560" font-family="sans-serif" font-size="14" fill="{text}"><rect width="1200" height="560" fill="{background}"/><text x="24" y="34" font-size="20">{source}  ·  {label}</text><text x="1170" y="34" text-anchor="end">{} – {}   ·   {}</text><text x="15" y="75">小節.拍</text><text x="15" y="396">Peak</text><text x="15" y="462">0</text><text x="15" y="522">秒</text>"##,
        meter.format(a),
        meter.format(b),
        &revision(p)[..10]
    );
    for pitch in low..=high {
        let py = y(pitch) + step * 0.5;
        if pitch % 12 == 0 || (step >= 15. || (step >= 6. && pitch % 3 == 0)) {
            let _ = write!(
                s,
                r##"<path d="M84 {py:.1}h1080" stroke="{row_line}"/><text x="75" y="{:.1}" text-anchor="end">{pitch}</text>"##,
                py + 5.
            );
        }
    }
    let mut last = -100.;
    for bar in meter.to_bbt(a).0..=meter.to_bbt(b).0 {
        for beat in 1..=meter.meter_at(bar).num {
            let tick = meter.from_bbt(bar, beat, 0);
            if !(a..=b).contains(&tick) {
                continue;
            }
            let px = x(tick);
            let (tier, color) = if beat == 1 {
                (GridTier::Bar, &bar_line)
            } else {
                (GridTier::Beat, &beat_line)
            };
            let width = GridLine::width(tier);
            let _ = write!(
                s,
                r#"<path stroke="{color}" stroke-width="{width}" d="M{px:.1} 82V505"/>"#
            );
            if px - last >= 56. {
                let sec = (px - 84.) / 1080. * out.left.len() as f64 / rate;
                let _ = write!(
                    s,
                    r#"<text x="{px:.1}" y="75" text-anchor="middle">{bar}.{beat}</text><text x="{px:.1}" y="522" text-anchor="middle">{sec:.2}</text>"#
                );
                last = px;
            }
        }
    }
    for ((track, start, end, pitch, velocity), changed) in notes {
        let color = if changed {
            accent
        } else {
            &palette[[13, 14, 12, 9, 6, 2, 15, 1][track.0 as usize % 8]]
        };
        let border = if changed { "white" } else { "none" };
        let _ = write!(
            s,
            r#"<rect x="{:.2}" y="{:.2}" width="{:.2}" height="{:.2}" rx="1" fill="{color}" stroke="{border}"><title>{track} · MIDI {pitch} · v{velocity} · {} – {}</title></rect>"#,
            x(start),
            y(pitch),
            (x(end) - x(start)).max(0.5),
            (step - 1.).max(1.),
            meter.format(start),
            meter.format(end)
        );
    }
    let _ = write!(
        s,
        r#"<path d="M84 452h1080" stroke="{bar_line}"/><path stroke="{wave}" d=""#
    );
    for i in 0..1080 {
        let span = i * out.left.len() / 1080..(i + 1) * out.left.len() / 1080;
        let peak = out.left[span.clone()]
            .iter()
            .chain(&out.right[span])
            .fold(0f32, |m, v| m.max(v.abs()))
            .min(1.)
            * 50.;
        let _ = write!(s, "M{} {:.1}v{:.1}", 84 + i, 452. - peak, 2. * peak);
    }
    let _ = write!(
        s,
        r#""/><text x="84" y="548" fill="{key}">MIDI · 楽器別</text><text x="275" y="548" fill="{accent}">白枠 · 変更音</text><text x="465" y="548" fill="{wave}">波形 · 左右の絶対ピーク (0–1)</text></svg>"#
    );
    s
}

/// The levels of a stretch of sound.
#[derive(Debug, Clone, PartialEq)]
pub struct Levels {
    pub peak_db: Option<f64>,
    pub rms_db: Option<f64>,
    /// Integrated loudness; `None` when too short (under 400 ms) or too quiet to gate.
    pub lufs: Option<f64>,
    /// Of left and right: 1 the same, 0 unrelated, -1 opposite.
    pub correlation: Option<f64>,
    /// The side's share of the power: 0 mono, 0.5 unrelated (or one side only), 1 opposite.
    pub width: Option<f64>,
    pub mid_db: Option<f64>,
    pub side_db: Option<f64>,
    /// Left over right; positive when the left is louder.
    pub balance_db: Option<f64>,
}

impl Levels {
    fn of(left: &[f32], right: &[f32], rate: u32) -> Levels {
        Self::with_loudness(left, right, integrated(left, right, rate).0)
    }

    fn with_loudness(left: &[f32], right: &[f32], lufs: Option<f64>) -> Levels {
        let (mut peak, mut ll, mut rr, mut lr) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        for (l, r) in left.iter().zip(right) {
            let (l, r) = (f64::from(*l), f64::from(*r));
            peak = peak.max(l.abs()).max(r.abs());
            ll += l * l;
            rr += r * r;
            lr += l * r;
        }
        let n = left.len().max(1) as f64;
        let (mid, side) = ((ll + 2.0 * lr + rr) / 4.0, (ll - 2.0 * lr + rr) / 4.0);
        let side = side.max(0.0);
        Levels {
            peak_db: amp_db(peak),
            rms_db: power_db((ll + rr) / (2.0 * n)),
            lufs,
            correlation: (ll > 0.0 && rr > 0.0).then(|| round(lr / (ll * rr).sqrt(), 1000.0)),
            width: (mid + side > 0.0).then(|| round(side / (mid + side), 1000.0)),
            mid_db: power_db(mid / n),
            side_db: power_db(side / n),
            balance_db: (ll > 0.0 && rr > 0.0).then(|| round(10.0 * (ll / rr).log10(), 100.0)),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "peak_db": self.peak_db,
            "rms_db": self.rms_db,
            "lufs": self.lufs,
            "correlation": self.correlation,
            "width": self.width,
            "mid_db": self.mid_db,
            "side_db": self.side_db,
            "balance_db": self.balance_db,
        })
    }
}

/// One bar of the stretch (the first and the last may be cut by the range).
#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub bar: u32,
    pub from_tick: i64,
    pub to_tick: i64,
    pub levels: Levels,
}

/// One band of the spectrum.
#[derive(Debug, Clone, PartialEq)]
pub struct Band {
    /// The nominal centre.
    pub hz: f64,
    pub from_hz: f64,
    pub to_hz: f64,
    /// The power in the band, dBFS; `None` when there is none.
    pub db: Option<f64>,
}

/// What [`listen`] heard.
#[derive(Debug, Clone, PartialEq)]
pub struct Heard {
    pub rate: u32,
    pub frames: u64,
    pub whole: Levels,
    pub true_peak_db: Option<f64>,
    /// Loudness range, LU (EBU Tech 3342); `None` for a stretch too short to have one.
    pub lra: Option<f64>,
    pub bars: Vec<Bar>,
    pub bands: Vec<Band>,
    /// Third-octave bands, or octave bands.
    pub thirds: bool,
    /// The spectrum's centre of gravity, Hz, from 20 Hz up.
    pub centroid_hz: Option<f64>,
    pub warnings: Vec<String>,
}

impl Heard {
    pub fn to_json(&self) -> Value {
        let mut whole = self.whole.to_json();
        whole["true_peak_db"] = json!(self.true_peak_db);
        whole["lra"] = json!(self.lra);
        json!({
            "sample_rate": self.rate,
            "frames": self.frames,
            "seconds": round(self.frames as f64 / f64::from(self.rate), 1000.0),
            "levels": whole,
            "bars": self.bars.iter().map(|b| {
                let mut v = b.levels.to_json();
                v["bar"] = json!(b.bar);
                v["from_tick"] = json!(b.from_tick);
                v["to_tick"] = json!(b.to_tick);
                v
            }).collect::<Vec<_>>(),
            "spectrum": {
                "bands": if self.thirds { "third" } else { "octave" },
                "centroid_hz": self.centroid_hz,
                "items": self.bands.iter().map(|b| json!({
                    "hz": b.hz,
                    "from_hz": b.from_hz,
                    "to_hz": b.to_hz,
                    "db": b.db,
                })).collect::<Vec<_>>(),
            },
            "warnings": self.warnings,
        })
    }
}

/// Renders ticks `[a, b)` of `select` at the song's rate and measures them.
pub fn listen(
    p: &Project,
    dir: Option<&Path>,
    catalog: Option<Arc<Catalog>>,
    select: Select,
    a: i64,
    b: i64,
    thirds: bool,
) -> CmdResult<Heard> {
    let (out, _) = render_range(p, dir, catalog, select, (a, b), None, None)?;
    Ok(analyse(p, &out, p.settings.sample_rate, a, b, thirds))
}

fn render_range(
    p: &Project,
    dir: Option<&Path>,
    catalog: Option<Arc<Catalog>>,
    select: Select,
    (a, b): (i64, i64),
    search: Option<&str>,
    progress: Option<&export::Progress>,
) -> CmdResult<(export::Rendered, Vec<Value>)> {
    let rate = p.settings.sample_rate;
    let r = f64::from(rate);
    let tmap = TempoMap::from_project(p);
    let (from, to) = (tmap.frame_at(a, r), tmap.frame_at(b, r));
    if to <= from {
        return Err(CmdError::invalid("解析する範囲の長さが 0 です"));
    }
    let mut builder = Builder::new(rate, dir.map(Path::to_path_buf));
    builder.set_catalog(catalog);
    if progress.is_some() && to - from > u64::from(rate) * 300 {
        return Err(CmdError::range("試聴は 300 秒以内にしてください"));
    }
    let out = export::render_with(&mut builder, p, select, from, to, 0, progress).map_err(|e| {
        if progress.is_some_and(export::Progress::timed_out) {
            CmdError::conflict("試聴が時間切れになりました")
        } else {
            CmdError::conflict(e.0)
        }
    })?;
    // Ask the instances that actually produced this render, including untouched controls.
    let mut matches = Vec::new();
    if let Some(search) = search {
        let query = search.trim().to_lowercase();
        for track in p.tracks.values() {
            for insert in &track.inserts {
                let units = builder.plugins().param_units(insert.id);
                let vst3 = insert.format.eq_ignore_ascii_case("vst3");
                for (id, name) in builder.plugins().param_titles(insert.id) {
                    if name.to_lowercase().contains(&query) {
                        matches.push(json!({
                            "track":track.id.to_string(), "plugin":insert.id.to_string(),
                            "device":insert.name, "param":id.to_string(), "name":name,
                            "unit":units.get(&id), "value_range":vst3.then_some([0,1]),
                        }));
                    }
                }
            }
        }
    }
    Ok((out, matches))
}

/// Measures a render of ticks `[a, b)` of `p`.
pub fn analyse(
    p: &Project,
    out: &export::Rendered,
    rate: u32,
    a: i64,
    b: i64,
    thirds: bool,
) -> Heard {
    let r = f64::from(rate);
    let tmap = TempoMap::from_project(p);
    let tm = p.time_map();
    let base = tmap.frame_at(a, r);
    let len = out.left.len();
    let frame = |tick: i64| ((tmap.frame_at(tick, r) - base) as usize).min(len);
    let mut bars = Vec::new();
    let mut bar = tm.to_bbt(a).0;
    loop {
        let (start, end) = (tm.bar_start(bar).max(a), tm.bar_start(bar + 1).min(b));
        if start >= b {
            break;
        }
        let (f0, f1) = (frame(start), frame(end));
        bars.push(Bar {
            bar,
            from_tick: start,
            to_tick: end,
            levels: Levels::of(&out.left[f0..f1], &out.right[f0..f1], rate),
        });
        bar += 1;
    }
    let (lufs, true_peak_db, lra) = integrated(&out.left, &out.right, rate);
    let (bands, centroid_hz) = spectrum(&out.left, &out.right, rate, thirds);
    Heard {
        rate,
        frames: len as u64,
        whole: Levels::with_loudness(&out.left, &out.right, lufs),
        true_peak_db,
        lra,
        bars,
        bands,
        thirds,
        centroid_hz,
        warnings: out.warnings.clone(),
    }
}

fn round(x: f64, by: f64) -> f64 {
    (x * by).round() / by
}

fn power_db(power: f64) -> Option<f64> {
    (power > 0.0).then(|| round(10.0 * power.log10(), 100.0))
}

fn amp_db(amp: f64) -> Option<f64> {
    (amp > 0.0).then(|| round(20.0 * amp.log10(), 100.0))
}

/// Integrated loudness, true peak and loudness range (EBU R 128).
fn integrated(left: &[f32], right: &[f32], rate: u32) -> (Option<f64>, Option<f64>, Option<f64>) {
    use ebur128::{EbuR128, Mode};
    let Ok(mut m) = EbuR128::new(2, rate, Mode::I | Mode::LRA | Mode::TRUE_PEAK) else {
        return (None, None, None);
    };
    if m.add_frames_planar_f32(&[left, right]).is_err() {
        return (None, None, None);
    }
    let lufs = m.loudness_global().ok().filter(|l| l.is_finite());
    let tp = (0..2)
        .filter_map(|c| m.true_peak(c).ok())
        .fold(0.0f64, f64::max);
    let lra = m.loudness_range().ok().filter(|l| l.is_finite());
    (
        lufs.map(|l| round(l, 100.0)),
        amp_db(tp),
        lra.filter(|_| lufs.is_some()).map(|l| round(l, 100.0)),
    )
}

struct Summary {
    centroid: Option<f64>,
    power: [f64; 3],
}

impl Summary {
    fn pct(&self, i: usize) -> Option<f64> {
        let sum: f64 = self.power.iter().sum();
        (sum > 0.0).then(|| round(100.0 * self.power[i] / sum, 100.0))
    }
}

/// Welch estimate over both channels, using half-overlapping Hann windows.
fn spectral_power(left: &[f32], right: &[f32], rate: u32) -> (Vec<f64>, Summary) {
    let r = f64::from(rate);
    // About 3 Hz a bin, so the lowest third-octave band has bins of its own.
    let n = ((rate / 3) as usize).next_power_of_two();
    let len = left.len();
    let mut starts: Vec<usize> = (0..)
        .map(|i| i * n / 2)
        .take_while(|s| s + n <= len)
        .collect();
    if starts.last().map_or(len > 0, |s| s + n < len) {
        starts.push(len.saturating_sub(n));
    }
    let twiddles: Vec<(f64, f64)> = (0..n / 2)
        .map(|k| {
            let a = -2.0 * PI * k as f64 / n as f64;
            (a.cos(), a.sin())
        })
        .collect();
    // The mean power of each bin, one-sided, over both channels.
    let mut power = vec![0.0f64; n / 2];
    let (mut re, mut im) = (vec![0.0f64; n], vec![0.0f64; n]);
    for &s in &starts {
        let w_len = n.min(len - s);
        let mut w2 = 0.0;
        re.iter_mut().for_each(|x| *x = 0.0);
        im.iter_mut().for_each(|x| *x = 0.0);
        for i in 0..w_len {
            let w = 0.5 - 0.5 * (2.0 * PI * i as f64 / w_len as f64).cos();
            w2 += w * w;
            // Left and right in one transform: z = l + i r.
            re[i] = w * f64::from(left[s + i]);
            im[i] = w * f64::from(right[s + i]);
        }
        if w2 == 0.0 {
            continue;
        }
        fft(&mut re, &mut im, &twiddles);
        for (k, p) in power.iter_mut().enumerate().skip(1) {
            let j = n - k;
            let both = re[k] * re[k] + im[k] * im[k] + re[j] * re[j] + im[j] * im[j];
            *p += both / (2.0 * n as f64 * w2);
        }
    }
    let frames = starts.len().max(1) as f64;
    let bin_hz = r / n as f64;
    let (mut sum, mut moment) = (0.0, 0.0);
    let mut groups = [0.0; 3];
    for (k, p) in power.iter_mut().enumerate() {
        *p /= frames;
        let hz = k as f64 * bin_hz;
        if hz >= 20.0 {
            sum += *p;
            moment += *p * hz;
            groups[usize::from(hz >= 150.0) + usize::from(hz >= 2000.0)] += *p;
        }
    }
    let centroid = (sum > 0.0).then(|| round(moment / sum, 10.0));
    (
        power,
        Summary {
            centroid,
            power: groups,
        },
    )
}

fn spectrum(left: &[f32], right: &[f32], rate: u32, thirds: bool) -> (Vec<Band>, Option<f64>) {
    let (power, summary) = spectral_power(left, right, rate);
    let r = f64::from(rate);
    let bin_hz = r / (2 * power.len()) as f64;
    let half = if thirds { 1.0 / 6.0 } else { 0.5 };
    let bands = THIRDS
        .iter()
        .enumerate()
        .filter(|(i, _)| thirds || i % 3 == 1)
        .filter_map(|(i, &hz)| {
            let exact = 1000.0 * 2f64.powf((i as i32 - KHZ) as f64 / 3.0);
            let (lo, hi) = (
                exact * 2f64.powf(-half),
                (exact * 2f64.powf(half)).min(r / 2.0),
            );
            (lo < r / 2.0).then(|| {
                let in_band: f64 = power
                    .iter()
                    .enumerate()
                    .filter(|(k, _)| (lo..hi).contains(&(*k as f64 * bin_hz)))
                    .map(|(_, p)| p)
                    .sum();
                Band {
                    hz,
                    from_hz: round(lo, 10.0),
                    to_hz: round(hi, 10.0),
                    db: power_db(in_band),
                }
            })
        })
        .collect();
    (bands, summary.centroid)
}

/// An in-place radix-2 FFT; `re.len()` is a power of two and `twiddles` holds e^(-2πik/n) for
/// k below n/2.
fn fft(re: &mut [f64], im: &mut [f64], twiddles: &[(f64, f64)]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut size = 2;
    while size <= n {
        let step = n / size;
        for start in (0..n).step_by(size) {
            for k in 0..size / 2 {
                let (wr, wi) = twiddles[k * step];
                let (a, b) = (start + k, start + k + size / 2);
                let tr = re[b] * wr - im[b] * wi;
                let ti = re[b] * wi + im[b] * wr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        size <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f64, amp: f64, rate: u32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| (amp * (2.0 * PI * hz * i as f64 / f64::from(rate)).sin()) as f32)
            .collect()
    }

    #[test]
    fn the_fft_matches_a_plain_dft() {
        let n = 64;
        let twiddles: Vec<(f64, f64)> = (0..n / 2)
            .map(|k| {
                let a = -2.0 * PI * k as f64 / n as f64;
                (a.cos(), a.sin())
            })
            .collect();
        let x: Vec<f64> = (0..n).map(|i| ((i * 7 % 13) as f64 - 6.0) / 6.0).collect();
        let y: Vec<f64> = (0..n).map(|i| ((i * 5 % 11) as f64 - 5.0) / 5.0).collect();
        let (mut re, mut im) = (x.clone(), y.clone());
        fft(&mut re, &mut im, &twiddles);
        for k in 0..n {
            let (mut sr, mut si) = (0.0, 0.0);
            for t in 0..n {
                let a = -2.0 * PI * (k * t) as f64 / n as f64;
                sr += x[t] * a.cos() - y[t] * a.sin();
                si += x[t] * a.sin() + y[t] * a.cos();
            }
            assert!(
                (re[k] - sr).abs() < 1e-9 && (im[k] - si).abs() < 1e-9,
                "bin {k}"
            );
        }
    }

    #[test]
    fn a_sine_lands_in_its_band_and_the_bands_add_up_to_the_rms() {
        let rate = 48_000;
        let x = sine(1000.0, 0.5, rate, rate as usize * 2);
        let (bands, centroid) = spectrum(&x, &x, rate, false);
        assert_eq!(bands.len(), 10);
        let k = bands.iter().find(|b| b.hz == 1000.0).unwrap();
        // 0.5 peak: -9.03 dBFS RMS.
        let want = 10.0 * (0.125f64).log10();
        assert!((k.db.unwrap() - want).abs() < 0.1, "{k:?}");
        for b in bands.iter().filter(|b| b.hz != 1000.0) {
            assert!(b.db.is_none_or(|d| d < want - 40.0), "{b:?}");
        }
        assert!((centroid.unwrap() - 1000.0).abs() < 5.0, "{centroid:?}");
        let thirds = spectrum(&x, &x, rate, true).0;
        assert_eq!(thirds.len(), 30);
        let top = thirds
            .iter()
            .max_by(|a, b| a.db.unwrap_or(-999.0).total_cmp(&b.db.unwrap_or(-999.0)))
            .unwrap();
        assert_eq!(top.hz, 1000.0);
    }

    #[test]
    fn width_and_correlation_tell_mono_from_wide() {
        let rate = 48_000;
        let x = sine(440.0, 0.5, rate, rate as usize);
        let neg: Vec<f32> = x.iter().map(|s| -s).collect();
        let quiet: Vec<f32> = x.iter().map(|s| s * 0.5).collect();
        let zero = vec![0.0f32; x.len()];
        let mono = Levels::of(&x, &x, rate);
        assert_eq!((mono.correlation, mono.width), (Some(1.0), Some(0.0)));
        assert_eq!(mono.side_db, None);
        let opposite = Levels::of(&x, &neg, rate);
        assert_eq!(
            (opposite.correlation, opposite.width),
            (Some(-1.0), Some(1.0))
        );
        let left = Levels::of(&x, &zero, rate);
        assert_eq!((left.correlation, left.width), (None, Some(0.5)));
        let lean = Levels::of(&x, &quiet, rate);
        assert!((lean.balance_db.unwrap() - 6.02).abs() < 0.01, "{lean:?}");
        let silent = Levels::of(&zero, &zero, rate);
        assert_eq!(
            (silent.peak_db, silent.rms_db, silent.lufs, silent.width),
            (None, None, None, None)
        );
    }
}
