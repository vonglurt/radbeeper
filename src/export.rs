// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Paul Richeson
//
// `export`: index.html and random.html, out of the logs.
//
// BYTE-FOR-BYTE THE PYTHON'S, like the log format. The pages are generated
// from files a fork publishes, and a page that changes by a character every
// time a different binary builds it is a diff in every commit the workflow
// makes. tests/test_differential.py runs both exports on the same logs and
// compares the files.
//
// WHAT THAT TAKES, beyond writing the same strings:
//
//   * the same float arithmetic in the same order, because every coordinate
//     in the charts is printed to a tenth and one ulp can move a rounding;
//   * `pow`, `exp` and `log10` from libm, as the Python calls them, rather
//     than whatever LLVM would rewrite `powf(x, 2.0)` into;
//   * CPython's compensated `sum()` for the one float sum the Python does
//     with `sum`, which since 3.12 is not a plain running total;
//   * `max` that keeps the FIRST of equals, as Python's does, which decides
//     the "most common value" when two counts tie.
//
// No plotting library, for the same reason there is no pyserial in the
// Python: a line and some axes are not worth a dependency.
use crate::audit;
use crate::{analysis, clock, entropy, log};
use std::collections::BTreeMap;
use std::fs;
use std::hint::black_box;
use std::io;
use std::path::{Path, PathBuf};

pub const DEFAULT_TITLE: &str = "Radiation monitor";
pub const RANDOM_TITLE: &str = "Where the random comes from";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const HOMEPAGE: &str = "https://github.com/vonglurt/radbeeper";
const TAGLINE: &str = "A GQ GMC Geiger-Muller counter on the desk";
const ENTROPY_BITS: i64 = entropy::ENTROPY_BITS as i64;

/// The screenshots the index links, when they are beside it.
const SHOTS: [&str; 9] = [
    "probe", "watch", "watch-filling", "watch-spectrum", "watch-plain",
    "log-output", "log-tabs", "commands", "watch-20s",
];

// ------------------------------------------------------- python's numbers ---

/// `"%.Nf"`. Rust's fixed formatting rounds the exact binary value half to
/// even, which is what C's printf does and so what Python's `%` does.
fn f(places: usize, v: f64) -> String {
    format!("{:.*}", places, v)
}

/// `"{:,}".format(n)`.
fn commas(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 {
        format!("-{}", out)
    } else {
        out
    }
}

/// `"%.0e"`, which writes a two-digit signed exponent where Rust writes `e-4`.
fn e0(v: f64) -> String {
    let s = format!("{:.0e}", v);
    match s.split_once('e') {
        Some((m, e)) => {
            let exp: i32 = e.parse().unwrap_or(0);
            format!("{}e{}{:02}", m, if exp < 0 { '-' } else { '+' }, exp.abs())
        }
        None => s,
    }
}

/// Python's `max(a, b)`: `a` unless `b` is strictly greater.
fn pymax(a: f64, b: f64) -> f64 {
    if b > a {
        b
    } else {
        a
    }
}

/// C's `pow`, called the way Python's `**` calls it. black_box keeps LLVM from
/// turning `pow(x, 2.0)` into `x * x` or `pow(10.0, x)` into `exp10(x)`, which
/// are close to the same number and not always the same bits.
fn pow(x: f64, y: f64) -> f64 {
    black_box(x).powf(black_box(y))
}

/// `math.log(x, 2)`, which is log(x) / log(2) and not log2(x).
fn log_2(x: f64) -> f64 {
    x.ln() / 2.0f64.ln()
}

/// CPython's `sum()` over floats (3.12 onwards): Neumaier's compensated sum.
fn py_sum(values: impl Iterator<Item = f64>) -> f64 {
    let (mut hi, mut lo) = (0.0f64, 0.0f64);
    for x in values {
        let t = hi + x;
        if hi.abs() >= x.abs() {
            lo += (hi - t) + x;
        } else {
            lo += (x - t) + hi;
        }
        hi = t;
    }
    if lo != 0.0 && lo.is_finite() {
        hi + lo
    } else {
        hi
    }
}

fn factorial(k: u32) -> f64 {
    (1..=k as u64).product::<u64>() as f64
}

fn poisson_pmf(lam: f64, k: u32) -> f64 {
    (-lam).exp() * pow(lam, k as f64) / factorial(k)
}

/// Python's `int()` and `float()` on a cell: surrounding whitespace allowed.
fn int_cell(s: &str) -> Option<i64> {
    s.trim().parse().ok()
}

fn float_cell(s: &str) -> Option<f64> {
    s.trim().parse().ok()
}

// ------------------------------------------------------------------ paths ---
//
// os.path's lexical rules, because the links on the page are relative paths
// the Python worked out, and a `./` or a `..` that differs is a byte that
// differs.

/// `os.path.abspath`: joined to the working directory, then normalised
/// lexically -- no symlinks resolved.
pub(crate) fn abspath(p: &str) -> String {
    let joined = if p.starts_with('/') {
        p.to_string()
    } else {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        join(&cwd.to_string_lossy(), p)
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

/// `os.path.join(a, b)` for two parts.
pub(crate) fn join(a: &str, b: &str) -> String {
    if b.starts_with('/') || a.is_empty() {
        b.to_string()
    } else if a.ends_with('/') {
        format!("{}{}", a, b)
    } else {
        format!("{}/{}", a, b)
    }
}

pub(crate) fn dirname(p: &str) -> String {
    match p.rfind('/') {
        Some(i) => {
            let head = &p[..=i];
            let trimmed = head.trim_end_matches('/');
            if trimmed.is_empty() {
                head.to_string()
            } else {
                trimmed.to_string()
            }
        }
        None => String::new(),
    }
}

pub(crate) fn basename(p: &str) -> &str {
    match p.rfind('/') {
        Some(i) => &p[i + 1..],
        None => p,
    }
}

/// `os.path.relpath(path, start)`.
pub(crate) fn relpath(path: &str, start: &str) -> String {
    let s = abspath(start);
    let p = abspath(path);
    let sl: Vec<&str> = s.split('/').filter(|x| !x.is_empty()).collect();
    let pl: Vec<&str> = p.split('/').filter(|x| !x.is_empty()).collect();
    let common = sl.iter().zip(pl.iter()).take_while(|(a, b)| a == b).count();
    let mut rel: Vec<&str> = vec![".."; sl.len() - common];
    rel.extend(&pl[common..]);
    if rel.is_empty() {
        ".".to_string()
    } else {
        rel.join("/")
    }
}

pub(crate) fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

// -------------------------------------------------------------- the clock ---

/// When the pages say they were generated.
///
/// SOURCE_DATE_EPOCH when it is set -- the reproducible-builds convention, and
/// the one hook the Python honours too -- so that two runs, or two
/// implementations, on the same logs write the same bytes. The wall clock
/// otherwise.
pub fn now() -> f64 {
    std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .unwrap_or_else(clock::now)
}

// -------------------------------------------------------------- summarise ---

#[derive(Default)]
pub struct Day {
    pub rows: u64,
    pub counts: i64,
    pub seconds: f64,
    pub peak: Option<f64>,
}

#[derive(Default)]
pub struct Hour {
    pub counts: i64,
    pub seconds: f64,
    pub peak: Option<f64>,
}

/// One counter's worth of logs, as the page draws it.
#[derive(Default)]
pub struct Counter {
    pub serial: String,
    pub rows: u64,
    pub counts: i64,
    pub seconds: f64,
    pub first: Option<f64>,
    pub last: Option<f64>,
    pub peak: Option<f64>,
    pub days: BTreeMap<String, Day>,
    pub hours: BTreeMap<i64, Hour>,
    /// The last sixty rows, oldest first, as the raw cells of the file.
    pub latest: Vec<(f64, Vec<String>)>,
    pub cpm: f64,
    pub usvh: f64,
    /// (file name, link relative to the page) for every log of this counter.
    pub links: Vec<(String, String)>,
    /// The row that holds `peak`, with the rows either side. See
    /// `isolated_peak`.
    pub peak_row: Option<PeakRow>,
    /// The last row through, as (when, counts a second), and whether the
    /// peak row is still waiting for the row after it.
    prev: Option<(f64, Option<f64>)>,
    open: bool,
    /// Per hour, the four sums the scatter is worked out from. See
    /// `counting`.
    pub scatter: BTreeMap<i64, Scatter>,
}

/// The row a counter's highest peak is in, and its neighbours as (when,
/// counts a second).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeakRow {
    pub when: f64,
    pub counts: i64,
    pub seconds: f64,
    pub rate: Option<f64>,
    pub before: Option<(f64, Option<f64>)>,
    pub after: Option<(f64, Option<f64>)>,
}

/// An hour's live half-minute rows, as the sums `counting` needs: how many,
/// their counts, their seconds, and the sum of counts squared over seconds.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Scatter {
    pub rows: i64,
    pub counts: i64,
    pub seconds: f64,
    pub q: f64,
}

fn raise(slot: &mut Option<f64>, v: Option<f64>) {
    if let Some(p) = v {
        if slot.map(|s| p > s).unwrap_or(true) {
            *slot = Some(p);
        }
    }
}

/// The cells the page reads, in the order it reads them: counts at 2,
/// seconds at 3, the first peak at 7, source at 10, site at 11. It is the
/// three-window header, which is what the page was written against.
const PAGE_COLUMNS: [&str; 12] = [
    "time", "cps", "counts", "seconds", "cpm_3", "cpm_30", "cpm_300",
    "peak_3", "peak_30", "peak_300", "src", "site",
];

/// (when, cells) for every row of a dated log, re-columned BY NAME into
/// `PAGE_COLUMNS`, header and blanks skipped.
///
/// IT WAS POSITIONAL, and every log written since the fourth window was added
/// was misread by it: `cpm_3000` came out under "Peak 3s", `peak_300` under
/// "Source" and `peak_3000` under "Site", and the peak card and the chart's
/// peaks were the 3000-second average. Each row is now read under the last
/// header above it -- a file can carry two, where the windows changed -- and
/// a file with no header at all is taken to be the three-window layout the
/// positions were written for.
fn read_rows(path: &Path) -> Vec<(f64, Vec<String>)> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    let page: Vec<String> = PAGE_COLUMNS.iter().map(|s| s.to_string()).collect();
    let mut names = page.clone();
    let mut out = Vec::new();
    for line in text.lines() {
        if line.starts_with('#') {
            let found = log::columns(line);
            if !found.is_empty() {
                names = found;
            }
            continue;
        }
        if let Some(when) = log::row_time(line) {
            let cells: Vec<&str> = line.split('\t').collect();
            out.push((when, log::align_row(&cells, &names, &page)));
        }
    }
    out
}

/// Per counter: the totals, the daily rollup, and the last rows seen.
///
/// The daily rollup is counts over seconds, not a mean of the per-row CPMs:
/// rows are not all the same length -- a service stopped mid-interval writes
/// a short one -- and averaging averages would weight a four-second row like
/// a thirty-second one.
pub fn summarise(directory: &Path, cpm_per_usvh: f64) -> BTreeMap<String, Counter> {
    let mut counters: BTreeMap<String, Counter> = BTreeMap::new();
    for (serial, path) in log::files(directory) {
        let c = counters.entry(serial.clone()).or_insert_with(|| Counter {
            serial: serial.clone(),
            ..Counter::default()
        });
        for (when, cells) in read_rows(&path) {
            let (counts, seconds) = match (
                cells.get(2).and_then(|s| int_cell(s)),
                cells.get(3).and_then(|s| float_cell(s)),
            ) {
                (Some(n), Some(s)) => (n, s),
                _ => continue,
            };
            let peak = cells.get(7).filter(|s| !s.is_empty()).and_then(|s| float_cell(s));
            c.rows += 1;
            c.counts += counts;
            c.seconds += seconds;
            c.first = Some(c.first.map_or(when, |f| if when < f { when } else { f }));
            c.last = Some(c.last.map_or(when, |l| if when > l { when } else { l }));
            // THE ROWS EITHER SIDE OF THE PEAK, kept as they go past: the row
            // before is held as each new peak is found, and the row after is
            // the next one through. See `isolated_peak`.
            let rate = if seconds > 0.0 { Some(counts as f64 / seconds) } else { None };
            if c.open {
                if let Some(r) = c.peak_row.as_mut() {
                    r.after = Some((when, rate));
                }
                c.open = false;
            }
            if let Some(p) = peak {
                if c.peak.map(|s| p > s).unwrap_or(true) {
                    c.peak_row = Some(PeakRow {
                        when,
                        counts,
                        seconds,
                        rate,
                        before: c.prev,
                        after: None,
                    });
                    c.open = true;
                }
            }
            c.prev = Some((when, rate));
            raise(&mut c.peak, peak);
            // HOW THE COUNTS SCATTER, an hour at a time. See `counting`.
            let live = cells.get(10).map(|s| s == log::SRC_LIVE).unwrap_or(false);
            if live && (SCATTER_SHORTEST..=SCATTER_LONGEST).contains(&seconds) {
                let s = c.scatter.entry((when / 3600.0).floor() as i64).or_default();
                s.rows += 1;
                s.counts += counts;
                s.seconds += seconds;
                s.q += (counts * counts) as f64 / seconds;
            }
            // An hour is the plot's resolution: eleven days of thirty-second
            // rows is 28,000 points, which is more ink than the page is wide.
            let h = c.hours.entry((when / 3600.0).floor() as i64).or_default();
            h.counts += counts;
            h.seconds += seconds;
            raise(&mut h.peak, peak);
            let d = c.days.entry(clock::format(when, "%Y-%m-%d")).or_default();
            d.rows += 1;
            d.counts += counts;
            d.seconds += seconds;
            raise(&mut d.peak, peak);
            c.latest.push((when, cells));
        }
    }
    for c in counters.values_mut() {
        c.latest.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        // Sixty rows is half an hour and about four screens. The rest of the
        // record is one link away as the file it already lives in.
        let keep = c.latest.len().saturating_sub(60);
        c.latest.drain(..keep);
        c.cpm = if c.seconds != 0.0 { c.counts as f64 * 60.0 / c.seconds } else { 0.0 };
        c.usvh = if cpm_per_usvh != 0.0 { c.cpm / cpm_per_usvh } else { 0.0 };
    }
    counters
}


/// The merged record: the room, at the precision the per-counter files round
/// away.
///
/// READ FROM ITS OWN FILE, NOT RECONSTRUCTED FROM THEIRS. `together` below
/// does the reconstruction -- it adds up the per-counter totals and reports
/// the pair -- and it is exactly as good as the rounded figures it is adding.
/// What it cannot recover at all is the INTERLEAVE: whether the tubes took
/// turns or fired together is a fact about arrival times that no per-counter
/// row records, and it is the difference between n tubes buying time
/// resolution and n tubes buying only precision. That is measured as it
/// happens and written down in `cpm-merged-*.tsv`; here it is read back.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Merged {
    pub rows: u64,
    /// RAW: every arrival off every tube, as integers, lossless.
    pub counts: i64,
    /// Wall seconds the rows cover, and the instrument-seconds behind them.
    /// With n tubes the second is n times the first, which is the whole
    /// arithmetic of a merge in two numbers.
    pub seconds: f64,
    pub tube_seconds: f64,
    /// The most tubes any row was written under.
    pub tubes: usize,
    /// MERGED: counts over tube-seconds, which is the rate of the ROOM and
    /// not the sum of the instruments.
    pub cpm: f64,
    pub usvh: f64,
    pub sigma: f64,
    /// INTERLEAVED: the mean gap between one tube's sample and the next
    /// tube's, weighted by the rows that measured it.
    pub interleave: Option<f64>,
    pub first: Option<f64>,
    pub last: Option<f64>,
    /// The last rows, oldest first, for the table.
    pub latest: Vec<(f64, Vec<String>)>,
}

/// The columns the page reads out of a merged log, by name.
const MERGED_COLUMNS: [&str; 10] = [
    "time", "tubes", "interleave", "counts", "seconds", "tube_seconds",
    "cps", "cps_raw", "cpm_30", "sigma_30",
];

/// The merged logs in a directory, folded into one summary.
///
/// None when there are none, which is every directory written before this
/// existed and every one written by the Python. The page simply leaves the
/// section out rather than drawing an empty one.
pub fn merged(directory: &Path, cpm_per_usvh: f64) -> Option<Merged> {
    let names: Vec<String> = MERGED_COLUMNS.iter().map(|s| s.to_string()).collect();
    let mut m = Merged::default();
    let mut gap = (0.0f64, 0u64);
    for path in log::merged_files(directory) {
        for (when, cells) in log::read_table(&path, &names) {
            let (counts, seconds) = match (
                cells.get(3).and_then(|s| int_cell(s)),
                cells.get(4).and_then(|s| float_cell(s)),
            ) {
                (Some(n), Some(s)) => (n, s),
                _ => continue,
            };
            m.rows += 1;
            m.counts += counts;
            m.seconds += seconds;
            m.tube_seconds += cells.get(5).and_then(|s| float_cell(s)).unwrap_or(seconds);
            if let Some(t) = cells.get(1).and_then(|s| int_cell(s)) {
                m.tubes = m.tubes.max(t.max(0) as usize);
            }
            // ROWS, NOT SECONDS, IS THE WEIGHT. Every row measured its own
            // interval's interleave over a similar number of hand-overs, and
            // a row that saw none contributes none rather than a zero -- a
            // zero gap means the tubes fired together, which is a real and
            // very different reading.
            if let Some(g) = cells.get(2).filter(|c| !c.is_empty()).and_then(|s| float_cell(s)) {
                gap.0 += g;
                gap.1 += 1;
            }
            m.first = Some(m.first.map_or(when, |f| if when < f { when } else { f }));
            m.last = Some(m.last.map_or(when, |l| if when > l { when } else { l }));
            m.latest.push((when, cells));
        }
    }
    if m.rows == 0 {
        return None;
    }
    m.latest.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let keep = m.latest.len().saturating_sub(20);
    m.latest.drain(..keep);
    m.cpm = if m.tube_seconds > 0.0 {
        m.counts as f64 * 60.0 / m.tube_seconds
    } else {
        0.0
    };
    m.usvh = if cpm_per_usvh != 0.0 { m.cpm / cpm_per_usvh } else { 0.0 };
    m.sigma = if m.counts > 0 { m.cpm / (m.counts as f64).sqrt() } else { 0.0 };
    m.interleave = (gap.1 > 0).then(|| gap.0 / gap.1 as f64);
    Some(m)
}

/// What two or more tubes in one room measured, taken together.
///
/// COUNTS-WEIGHTED, WHICH IS THE ONLY DEFENSIBLE MEAN. Adding the counts and
/// adding the seconds gives the rate of the pair; averaging the two rates
/// instead would give a tube that recorded for an hour the same say as one
/// that recorded for a week. Two counters do NOT double the dose -- what
/// doubles is the evidence, and the whole benefit lands in `sigma`.
#[derive(Debug, Clone, PartialEq)]
pub struct Together {
    pub tubes: usize,
    pub counts: i64,
    pub seconds: f64,
    pub cpm: f64,
    pub usvh: f64,
    /// One sigma on `cpm`, in CPM. Arrivals are Poisson, so the whole of the
    /// uncertainty is the count behind the number: N gives 1/sqrt(N).
    pub sigma: f64,
    /// The widest disagreement between any two tubes, in sigmas, and which
    /// pair it was. None when there is only one tube, or no overlap to judge.
    pub worst: Option<(f64, String, String)>,
}

/// One tube's rate and its uncertainty, in counts per second.
fn rate_of(c: &Counter) -> Option<(f64, f64)> {
    if c.seconds <= 0.0 || c.counts <= 0 {
        return None;
    }
    let r = c.counts as f64 / c.seconds;
    Some((r, r / (c.counts as f64).sqrt()))
}

/// The pair, taken together -- None unless at least two tubes have counts.
pub fn together(counters: &BTreeMap<String, Counter>, cpm_per_usvh: f64) -> Option<Together> {
    let live: Vec<(&String, &Counter)> = counters
        .iter()
        .filter(|(_, c)| c.seconds > 0.0 && c.counts > 0)
        .collect();
    if live.len() < 2 {
        return None;
    }
    let counts: i64 = live.iter().map(|(_, c)| c.counts).sum();
    let seconds: f64 = live.iter().map(|(_, c)| c.seconds).sum();
    let cpm = counts as f64 * 60.0 / seconds;
    // DO THEY AGREE? Two identical tubes in one room should, to within a
    // couple of sigma; a difference that keeps growing is the tubes being
    // different, not the room being interesting, and it is the one question
    // a second instrument exists to answer.
    let mut worst: Option<(f64, String, String)> = None;
    for i in 0..live.len() {
        for j in i + 1..live.len() {
            let (Some((ra, sa)), Some((rb, sb))) = (rate_of(live[i].1), rate_of(live[j].1))
            else {
                continue;
            };
            let sd = (sa * sa + sb * sb).sqrt();
            if sd <= 0.0 {
                continue;
            }
            let z = ((ra - rb) / sd).abs();
            if worst.as_ref().map_or(true, |(w, _, _)| z > *w) {
                worst = Some((z, live[i].0.clone(), live[j].0.clone()));
            }
        }
    }
    Some(Together {
        tubes: live.len(),
        counts,
        seconds,
        cpm,
        usvh: if cpm_per_usvh != 0.0 { cpm / cpm_per_usvh } else { 0.0 },
        sigma: cpm / (counts as f64).sqrt(),
        worst,
    })
}

/// How to read a disagreement, in the words it deserves.
pub fn agreement(z: f64) -> &'static str {
    if z < 2.0 {
        "they agree"
    } else if z < 4.0 {
        "they differ -- watch it"
    } else {
        "they disagree -- not the same measurement"
    }
}

/// A round number at or above value, for an axis somebody can read.
pub fn nice_ceiling(value: f64) -> f64 {
    if value <= 0.0 {
        return 1.0;
    }
    let power = pow(10.0, value.log10().floor());
    for step in [1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0] {
        if value <= step * power {
            return step * power;
        }
    }
    10.0 * power
}

/// [(unix time, mean CPM, peak CPM or None)] per hour, in order.
pub fn hour_series(c: &Counter) -> Vec<(f64, f64, Option<f64>)> {
    c.hours
        .iter()
        .filter(|(_, h)| h.seconds != 0.0)
        .map(|(hour, h)| (*hour as f64 * 3600.0, h.counts as f64 * 60.0 / h.seconds, h.peak))
        .collect()
}

// ------------------------------------------------------ the record's shape ---

/// How far clear of the next a peak must stand to be drawn over the top of
/// the hourly chart rather than set its scale: a decade.
pub const AXIS_GAP: f64 = 10.0;
/// The most hours that can be drawn over the top. More than this a decade
/// clear of the rest is not an hour or two that went wrong, it is the record.
pub const AXIS_MOST_OVER: usize = 8;
/// The fewest hourly peaks before any is called clear of the rest: a day of
/// them. Two hours of record has no "rest".
pub const AXIS_LEAST_HOURS: usize = 24;
/// How far apart, in the chart's units, two marks over the top must be for
/// both to carry their number: "189,720 CPM" is about seventy wide.
pub const OVER_LABEL_GAP: f64 = 80.0;

/// The largest hourly peak the chart's scale is drawn to, or None.
///
/// ONE ROW USED TO SET THE PAPER. The top of the axis was the decade above the
/// highest value on it, peaks included, so a single half-minute at 189,720
/// CPM on a counter whose hours peak in the hundreds put two empty decades
/// over everything else and pressed the month into the foot of the chart.
/// The record is not wrong to have that row -- it is what the counter logged
/// -- but the scale is a choice, and it should be the scale of the record
/// rather than of its worst moment.
///
/// SO A PEAK A DECADE CLEAR OF THE NEXT DOES NOT SET IT. The peaks are taken
/// highest first; wherever one of the top `AXIS_MOST_OVER` stands more than
/// `AXIS_GAP` times the one below it, it and everything above it are left off
/// the scale -- and drawn anyway, as a mark on the top edge with its value
/// (see `svg_plot`), and listed under the chart. A tail that climbs a step at
/// a time is all kept: only a gap of a decade parts a peak from the rest.
pub fn axis_peak(peaks: &[f64]) -> Option<f64> {
    let mut p = peaks.to_vec();
    p.sort_by(|a, b| b.total_cmp(a));
    if p.is_empty() {
        return None;
    }
    let mut k = 0;
    if p.len() >= AXIS_LEAST_HOURS {
        for i in 0..AXIS_MOST_OVER.min(p.len() - 1) {
            if p[i] > AXIS_GAP * p[i + 1] {
                k = i + 1;
            }
        }
    }
    Some(p[k])
}

/// (lo, hi) of the hourly chart's log axis, on decades; None if empty.
///
/// The foot is the decade under the lowest value on the chart, as it always
/// was. The top is the decade over the hourly means and the peaks
/// `axis_peak` keeps: a mean is never left off, because the mean is the
/// measurement and the peaks are its weather.
pub fn axis_range(series: &[(f64, f64, Option<f64>)]) -> Option<(f64, f64)> {
    let means: Vec<f64> = series.iter().map(|s| s.1).filter(|m| *m > 0.0).collect();
    let peaks: Vec<f64> = series.iter().filter_map(|s| s.2).filter(|p| *p != 0.0).collect();
    let mut values = means.clone();
    values.extend(peaks.iter().copied());
    if values.is_empty() {
        return None;
    }
    let mut top = means;
    top.extend(axis_peak(&peaks));
    // min() and max() as Python's: the first of equals.
    let vmin = values.iter().copied().fold(values[0], |a, b| if b < a { b } else { a });
    let vmax = top.iter().copied().fold(top[0], |a, b| if b > a { b } else { a });
    let lo = pow(10.0, vmin.log10().floor());
    let mut hi = pow(10.0, vmax.log10().ceil());
    if hi <= lo {
        hi = lo * 10.0;
    }
    Some((lo, hi))
}

/// [(hour, peak)] for every hourly peak above the top of the chart.
pub fn over_axis(series: &[(f64, f64, Option<f64>)]) -> Vec<(f64, f64)> {
    let hi = match axis_range(series) {
        Some((_, hi)) if series.len() >= 2 => hi,
        _ => return Vec::new(),
    };
    series
        .iter()
        .filter_map(|s| s.2.filter(|p| *p != 0.0 && *p > hi).map(|p| (s.0, p)))
        .collect()
}

/// A neighbour of the peak row has to be this close to it, in seconds, to be
/// "the row either side" -- a row on the far side of a gap is not.
pub const ISOLATED_WITHIN: f64 = 90.0;
/// And has counted under this fraction of its rate, as its reciprocal.
pub const ISOLATED_RATIO: f64 = 10.0;

/// (before, after) rates, in counts a second, if the highest peak is one row
/// standing alone; None otherwise.
///
/// THE PEAK CARD IS ONE NUMBER, and a number cannot say whether it was a
/// minute of something or one row of nothing. So the row that holds it is
/// looked at with the rows either side: when both are within
/// `ISOLATED_WITHIN` seconds of it and each counted under a tenth of its
/// rate, the peak is one row on its own, and the page says so beside it --
/// and keeps it, because it is what the counter logged. A source carried past
/// the tube raises the rows around it too; this does not fire for that.
pub fn isolated_peak(c: &Counter) -> Option<(f64, f64)> {
    let r = c.peak_row.as_ref()?;
    let rate = r.rate?;
    let (bw, br) = r.before?;
    let (aw, ar) = r.after?;
    let (br, ar) = (br?, ar?);
    if (r.when - bw).abs() > ISOLATED_WITHIN || (aw - r.when).abs() > ISOLATED_WITHIN {
        return None;
    }
    if !(ISOLATED_RATIO * br < rate && ISOLATED_RATIO * ar < rate) {
        return None;
    }
    Some((br, ar))
}

/// The rows the scatter is measured on: live, and a whole half minute long.
pub const SCATTER_SHORTEST: f64 = 29.0;
pub const SCATTER_LONGEST: f64 = 31.5;
/// The fewest such rows an hour needs to be measured at all.
pub const SCATTER_LEAST_ROWS: i64 = 100;
/// The fewest measured hours before the page gives a verdict: a day of them.
pub const SCATTER_LEAST_HOURS: usize = 24;
/// Under this is Poisson-like. One hour of 120 rows measures the dispersion
/// to about 0.13, so a tube that is counting honestly comes under it in very
/// nearly every hour.
pub const SCATTER_POISSON: f64 = 1.3;

/// How a counter's half-minute counts scatter within the hour: (median
/// dispersion, hours under `SCATTER_POISSON`, hours measured), or None when
/// fewer than `SCATTER_LEAST_HOURS` hours could be measured.
///
/// A GEIGER TUBE IS A POISSON SOURCE, AND THAT IS A TEST. Counts from a tube
/// in a steady room scatter by exactly as much as their own number allows --
/// a variance equal to the mean -- and an hour is short enough for the room
/// to be steady in. So within each hour the dispersion of the row counts is
/// worked out, and for an honest tube it is 1. A counter that gives bursts of
/// counts that are not the room -- a tube breaking down, high voltage that
/// wanders, noise on its power -- scatters several times more, and no
/// averaging of its rows makes them a measurement of the room.
///
/// PEARSON'S, NOT THE VARIANCE OVER THE MEAN OF THE COUNTS. Rows are not all
/// one length -- one counter writes thirty-second rows and another
/// thirty-one -- and scaling them to a common length scales the dispersion
/// with them. Each row is instead compared with what the hour's rate gives
/// for its own length: the sum of (N - r s)^2 / (r s), over n - 1, which is 1
/// for Poisson counts whatever the row lengths are. Expanded, it needs only
/// the four sums in `Scatter`: (S/C) * Q - C, over n - 1.
///
/// LIVE ROWS ONLY, A HALF MINUTE LONG. A short row is the end of a session,
/// and a flash row is the counter's own memory read back after the fact; the
/// test is of the counts a reader saw arrive.
pub fn counting(c: &Counter) -> Option<(f64, usize, usize)> {
    let mut ds: Vec<f64> = c
        .scatter
        .values()
        .filter(|s| s.rows >= SCATTER_LEAST_ROWS && s.counts > 0)
        .map(|s| (s.seconds / s.counts as f64 * s.q - s.counts as f64) / (s.rows - 1) as f64)
        .collect();
    if ds.len() < SCATTER_LEAST_HOURS {
        return None;
    }
    ds.sort_by(|a, b| a.total_cmp(b));
    let m = ds.len() / 2;
    let median = if ds.len() % 2 == 1 { ds[m] } else { (ds[m - 1] + ds[m]) / 2.0 };
    Some((median, ds.iter().filter(|d| **d < SCATTER_POISSON).count(), ds.len()))
}

// ------------------------------------------------------------- the charts ---

/// How many midnights apart the dates under a chart are written.
///
/// A DATE IS FORTY PIXELS WIDE AND TWO MONTHS OF DAYS ARE SEVENTEEN APART.
/// With a name at every midnight the foot of the chart was one unbroken smear
/// of overlapping letters, and a line up the paper at each of them was a comb
/// in front of the trace. So at most a dozen dates are written, each with its
/// line; every other midnight keeps a tick on the axis, which is enough to
/// count days by. Every day, every second day, then by weeks, because those
/// are the strides somebody reading dates expects.
pub fn label_every(days: usize) -> usize {
    const STEPS: [usize; 9] = [1, 2, 7, 14, 28, 56, 112, 224, 448];
    STEPS.iter().copied().find(|every| days <= 12 * every).unwrap_or(448)
}

/// The midnights between two times, a day apart, as the Python's loop adds
/// them up: by repeated addition, so the last of sixty is the same double.
fn midnights(t0: f64, t1: f64) -> Vec<f64> {
    let day = 86400.0;
    let mut ticks = Vec::new();
    let mut t = t0 - t0.rem_euclid(day) + day;
    while t < t1 {
        ticks.push(t);
        t += day;
    }
    ticks
}

/// The marks along the foot of a chart: a date and a line up the paper at
/// the midnights `label_every` picks, and a tick on the axis at the rest.
fn day_marks(out: &mut Vec<String>, ticks: &[f64], x_of: impl Fn(f64) -> f64, top: i64, foot: i64, height: i64) {
    let every = label_every(ticks.len());
    for (i, t) in ticks.iter().enumerate() {
        let x = f(1, x_of(*t));
        if i % every != 0 {
            out.push(format!(
                "<line class=\"tick\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
                x, foot, x, foot + 5
            ));
            continue;
        }
        out.push(format!(
            "<line class=\"grid\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
            x, top, x, foot
        ));
        out.push(format!(
            "<text class=\"xlab\" x=\"{}\" y=\"{}\">{}</text>",
            x,
            height - 8,
            clock::format(*t, "%b %-d")
        ));
    }
}

/// An inline SVG line chart of CPM by the hour, on a log axis.
///
/// THE LINE BREAKS OVER A GAP rather than running across it: an hour the
/// counter was not recording is not an hour of zero. THE AXIS IS LOGARITHMIC
/// because the data is -- background near 40 CPM, peaks two hundred times
/// that.
pub fn svg_plot(series: &[(f64, f64, Option<f64>)]) -> String {
    let (width, height, pad_l, pad_b, pad_t, pad_r) = (1120i64, 1216i64, 52i64, 26i64, 28i64, 24i64);
    if series.len() < 2 {
        return String::new();
    }
    // THE TOP IS THE RECORD'S, NOT ITS WORST HOUR'S: see `axis_peak`. A peak
    // above it is drawn up to the edge and marked there with its value.
    let (lo, hi) = match axis_range(series) {
        Some(r) => r,
        None => return String::new(),
    };
    let span_y = hi.log10() - lo.log10();
    let t0 = series[0].0;
    let t1 = series[series.len() - 1].0;
    let span = if t1 - t0 != 0.0 { t1 - t0 } else { 1.0 };
    let iw = width - pad_l - pad_r;
    let ih = height - pad_t - pad_b;
    let x_of = |t: f64| pad_l as f64 + iw as f64 * (t - t0) / span;
    let y_of = |v: f64| {
        pad_t as f64 + ih as f64 * (1.0 - (pymax(v, lo).log10() - lo.log10()) / span_y)
    };
    // An hour and a half between points means an hour went unrecorded.
    let step = 3600.0 * 1.5;
    let path = |points: &[(f64, Option<f64>)]| -> String {
        let mut d: Vec<String> = Vec::new();
        let mut pen = false;
        let mut last: Option<f64> = None;
        for (t, v) in points {
            let v = match v {
                Some(v) => *v,
                None => {
                    pen = false;
                    last = Some(*t);
                    continue;
                }
            };
            let letter = if !pen || last.map(|l| t - l > step).unwrap_or(false) { "M" } else { "L" };
            d.push(format!("{}{} {}", letter, f(1, x_of(*t)), f(1, y_of(v))));
            pen = true;
            last = Some(*t);
        }
        d.join(" ")
    };

    let mut out = vec![format!(
        "<svg class=\"plot\" viewBox=\"0 0 {} {}\" width=\"100%\" \
         preserveAspectRatio=\"xMidYMid meet\" role=\"img\" \
         aria-label=\"counts per minute over time\">",
        width, height
    )];
    // y grid: one line per decade, with the halfway marks left unlabelled.
    let mut decade = lo;
    while decade <= hi * 1.0001 {
        let y = f(1, y_of(decade));
        out.push(format!(
            "<line class=\"grid\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
            pad_l, y, width - pad_r, y
        ));
        out.push(format!(
            "<text class=\"ylab\" x=\"{}\" y=\"{}\">{}</text>",
            pad_l - 8,
            f(1, y_of(decade) + 4.0),
            commas(decade as i64)
        ));
        for minor in [2.0, 5.0] {
            let v = decade * minor;
            if v < hi {
                let ym = f(1, y_of(v));
                out.push(format!(
                    "<line class=\"grid minor\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
                    pad_l, ym, width - pad_r, ym
                ));
            }
        }
        decade *= 10.0;
    }
    // x ticks a day apart; label_every says which of them carry a date and a
    // line up the paper, and the rest are a tick on the axis.
    day_marks(&mut out, &midnights(t0, t1), x_of, pad_t, pad_t + ih, height);
    // min(p, hi), as Python's min: hi only when it is the lesser.
    let peaks: Vec<(f64, Option<f64>)> =
        series.iter().map(|s| (s.0, s.2.map(|p| if hi < p { hi } else { p }))).collect();
    let means: Vec<(f64, Option<f64>)> = series.iter().map(|s| (s.0, Some(s.1))).collect();
    out.push(format!("<path class=\"peak\" d=\"{}\"/>", path(&peaks)));
    out.push(format!("<path class=\"mean\" d=\"{}\"/>", path(&means)));
    // OVER THE TOP, AND SAID SO. The trace runs up to the edge, and the edge
    // carries a mark and the number the paper had no room for: a peak left
    // off the scale is not a peak left off the chart.
    //
    // ONE NUMBER PER STRETCH OF EDGE. Two hours over the top in one night are
    // a pixel apart, and two labels a pixel apart are one smudge; so a mark
    // within OVER_LABEL_GAP of the last labelled one gets its mark and no
    // number, and the note under the chart lists every one of them.
    let mut labelled: Option<f64> = None;
    for (t, p) in over_axis(series) {
        let x = x_of(t);
        out.push(format!(
            "<path class=\"over\" d=\"M{} {}L{} {}L{} {}Z\"/>",
            f(1, x - 5.0),
            pad_t + 9,
            f(1, x),
            pad_t,
            f(1, x + 5.0),
            pad_t + 9
        ));
        if labelled.map(|l| x - l < OVER_LABEL_GAP).unwrap_or(false) {
            continue;
        }
        labelled = Some(x);
        let (class, lx) = if x <= pad_l as f64 + iw as f64 / 2.0 {
            ("overlab", x + 8.0)
        } else {
            ("overlab end", x - 8.0)
        };
        out.push(format!(
            "<text class=\"{}\" x=\"{}\" y=\"{}\">{} CPM</text>",
            class,
            f(1, lx),
            pad_t + 9,
            commas(p as i64)
        ));
    }
    out.push(format!(
        "<text class=\"ycap\" x=\"{}\" y=\"{}\">CPM, log</text>",
        pad_l - 44,
        pad_t - 14
    ));
    out.push("</svg>".to_string());
    out.concat()
}


/// Every tube's hourly mean on one pair of axes, in one colour each.
///
/// THE POINT IS THE TRACKING, NOT THE VALUES. Two counters watching one room
/// should draw the same shape; where they part company is where something is
/// wrong with a tube, a cable or a pass-through, and no table of averages
/// shows that as fast as two lines that stop being parallel.
///
/// THE CAPTION STANDS ABOVE THE PAPER, in the sixteen pixels pad_t grew by.
/// It used to sit ten below the top, on the same line as the top decade's
/// label, and the two were printed through each other.
pub fn svg_overlay(series: &[(String, Vec<(f64, f64, Option<f64>)>)]) -> String {
    let (width, height, pad_l, pad_b, pad_t, pad_r) = (1120i64, 576i64, 52i64, 26i64, 28i64, 24i64);
    let live: Vec<&(String, Vec<(f64, f64, Option<f64>)>)> =
        series.iter().filter(|(_, s)| s.len() >= 2).collect();
    if live.len() < 2 {
        return String::new();
    }
    let values: Vec<f64> = live
        .iter()
        .flat_map(|(_, s)| s.iter().map(|p| p.1))
        .filter(|m| *m > 0.0)
        .collect();
    if values.is_empty() {
        return String::new();
    }
    let vmin = values.iter().copied().fold(values[0], |a, b| if b < a { b } else { a });
    let vmax = values.iter().copied().fold(values[0], |a, b| if b > a { b } else { a });
    let lo = pow(10.0, vmin.log10().floor());
    let mut hi = pow(10.0, vmax.log10().ceil());
    if hi <= lo {
        hi = lo * 10.0;
    }
    let span_y = hi.log10() - lo.log10();
    let t0 = live.iter().map(|(_, s)| s[0].0).fold(f64::INFINITY, f64::min);
    let t1 = live
        .iter()
        .map(|(_, s)| s[s.len() - 1].0)
        .fold(f64::NEG_INFINITY, f64::max);
    let span = if t1 - t0 != 0.0 { t1 - t0 } else { 1.0 };
    let iw = width - pad_l - pad_r;
    let ih = height - pad_t - pad_b;
    let x_of = |t: f64| pad_l as f64 + iw as f64 * (t - t0) / span;
    let y_of = |v: f64| {
        pad_t as f64 + ih as f64 * (1.0 - (pymax(v, lo).log10() - lo.log10()) / span_y)
    };
    let step = 3600.0 * 1.5;

    let mut out = vec![format!(
        "<svg class=\"plot\" viewBox=\"0 0 {} {}\" width=\"100%\" \
         preserveAspectRatio=\"xMidYMid meet\" role=\"img\" \
         aria-label=\"counts per minute over time, every counter\">",
        width, height
    )];
    let mut decade = lo;
    while decade <= hi * 1.0001 {
        let y = f(1, y_of(decade));
        out.push(format!(
            "<line class=\"grid\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
            pad_l, y, width - pad_r, y
        ));
        out.push(format!(
            "<text class=\"ylab\" x=\"{}\" y=\"{}\">{}</text>",
            pad_l - 8,
            f(1, y_of(decade) + 4.0),
            commas(decade as i64)
        ));
        decade *= 10.0;
    }
    day_marks(&mut out, &midnights(t0, t1), x_of, pad_t, pad_t + ih, height);
    for (i, (serial, points)) in live.iter().enumerate() {
        let mut d: Vec<String> = Vec::new();
        let mut last: Option<f64> = None;
        for (when, mean, _) in points.iter() {
            let letter = if last.map(|l| when - l > step).unwrap_or(true) { "M" } else { "L" };
            d.push(format!("{}{} {}", letter, f(1, x_of(*when)), f(1, y_of(*mean))));
            last = Some(*when);
        }
        out.push(format!(
            "<path class=\"tube t{}\" d=\"{}\"/>",
            i % 4,
            d.join(" ")
        ));
        out.push(format!(
            "<text class=\"key t{}\" x=\"{}\" y=\"{}\">{}</text>",
            i % 4,
            pad_l + 8,
            pad_t + 16 + 15 * i as i64,
            esc(serial)
        ));
    }
    out.push(format!(
        "<text class=\"ycap\" x=\"{}\" y=\"{}\">CPM, log</text>",
        pad_l - 44,
        pad_t - 14
    ));
    out.push("</svg>".to_string());
    out.concat()
}

pub fn esc(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The <head> and the one stylesheet both generated pages use.
///
/// Two pages that look like two different projects is how a reader stops
/// believing they came from the same program, so the rules live here once
/// and random.html adds only what is peculiar to it.
pub fn page_head(title: &str, extra: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = [
        "<!doctype html>",
        "<html lang=\"en\"><head><meta charset=\"utf-8\">",
        "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    out.push(format!("<title>{}</title>", esc(title)));
    out.push("<style>".to_string());
    for rule in STYLE.iter().chain(extra.iter()) {
        out.push(rule.to_string());
    }
    out.push("</style></head><body><main>".to_string());
    out
}

const STYLE: &[&str] = &[
    // THE WINDOW'S COLOURS, BY ITS OWN NAMES FOR THEM. radbeeper-gui's Skin
    // is where these come from: on the page, the green and the warm of its
    // paper skin by day and of its dark skin by night, and the dark skin's
    // ground. The charts are another matter. The window's drum paper is dark
    // in both of its skins, so --face, --ink, --trace and --raised are said
    // once and no colour scheme changes them: a chart on this page is the
    // same instrument at noon and at midnight, as the window's is.
    ":root{color-scheme:light dark;--fg:#181818;--bg:#faf9f7;\
     --dim:#6b6b6b;--line:#e0ddd8;--card:#fff;--accent:#3d7a2e;\
     --warn:#a33b20;--face:#0a0d14;--ink:#9ea3b8;--trace:#66d98c;\
     --raised:#fa9e40}",
    "@media (prefers-color-scheme:dark){:root{--fg:#ccd6eb;--bg:#1e1e2e;\
     --dim:#9ea3b8;--line:#34374d;--card:#26273a;--accent:#66d98c;\
     --warn:#fa9e40}}",
    "body{margin:0;padding:2rem 1rem;background:var(--bg);color:var(--fg);\
     font:15px/1.55 system-ui,-apple-system,Segoe UI,sans-serif}",
    "main{max-width:1100px;margin:0 auto}",
    "h1{font-size:1.6rem;margin:0 0 .2rem}",
    "h2{font-size:1.1rem;margin:2.2rem 0 .6rem;font-weight:600}",
    ".sub{color:var(--dim);margin:0 0 1rem}",
    ".lede{max-width:70ch;margin:0 0 2rem;font-size:1rem;line-height:1.6}",
    ".lede a{color:var(--accent)}",
    ".how{margin-top:2.6rem}",
    ".how h3{margin:1.6rem 0 .3rem;font-size:1rem}",
    ".how p{margin:.35rem 0;max-width:68ch}",
    ".how pre{background:var(--card);border:1px solid var(--line);\
     border-radius:8px;padding:.6rem .9rem;overflow-x:auto;\
     font-size:.84rem;margin:.5rem 0}",
    ".how img{border:1px solid var(--line);border-radius:8px;\
     margin:.6rem 0;max-width:100%}",
    ".how figure{margin:.8rem 0 1.2rem}",
    ".how figcaption{color:var(--dim);font-size:.82rem;margin-top:.3rem}",
    ".cards{display:grid;gap:.9rem;\
     grid-template-columns:repeat(auto-fit,minmax(190px,1fr))}",
    ".card{background:var(--card);border:1px solid var(--line);\
     border-radius:10px;padding:.9rem 1rem}",
    ".card .k{color:var(--dim);font-size:.78rem;text-transform:uppercase;\
     letter-spacing:.04em}",
    ".card .v{font-size:1.5rem;font-variant-numeric:tabular-nums;\
     margin-top:.15rem}",
    ".card .n{color:var(--dim);font-size:.8rem}",
    ".plotwrap{background:var(--face);border:1px solid var(--line);\
     border-radius:10px;padding:.9rem 1rem 0;margin-top:.9rem}",
    ".plot{display:block;height:auto}",
    // FEW LINES AND FAINT ONES. The grid is the ink of the labels at a sixth
    // of its strength, and the halfway marks at less than half of that: there
    // to be found by an eye that goes looking, and not seen by one reading
    // the trace.
    ".plot .grid{stroke:var(--ink);stroke-width:1;stroke-opacity:.16}",
    ".plot .minor{stroke-opacity:.07}",
    ".plot .tick{stroke:var(--ink);stroke-width:1;stroke-opacity:.55}",
    // GREEN IS WHAT THE ROOM DOES AND WARM IS WHAT WAS RAISED, as on the
    // window's drums. The mean is the line somebody is here to read, so it is
    // the heavier of the two; the peaks are a hair of orange behind it.
    ".plot .mean{fill:none;stroke:var(--trace);stroke-width:1.8;\
     stroke-linejoin:round;stroke-linecap:round}",
    ".plot .peak{fill:none;stroke:var(--raised);stroke-width:.9;\
     stroke-linejoin:round;stroke-linecap:round;opacity:.6}",
    // A PEAK OVER THE TOP is the warm of the trace it ends, and solid rather
    // than a hair of it, because it is the one thing on the chart that was
    // moved to fit.
    ".plot .over{fill:var(--raised);stroke:none}",
    ".plot .overlab{fill:var(--raised);text-anchor:start}",
    ".plot .overlab.end{text-anchor:end}",
    // One colour per tube, shared by its line and its key, so the overlay is
    // read by colour and needs no legend anywhere else. They are the first
    // four of the window's needles.
    //
    // THE COLOUR IS SAID ONCE AND EACH TAKES IT ITS OWN WAY: the line as its
    // stroke and the name as its fill. When .t0 set both, it set them after
    // .tube's fill:none and won, and every tube's line was drawn as a filled
    // shape closed across its own gaps.
    ".plot .tube{fill:none;stroke:currentColor;stroke-width:1.6;\
     stroke-linejoin:round;stroke-linecap:round;opacity:.9}",
    ".plot .key{fill:currentColor;font-size:12px;text-anchor:start}",
    ".plot .t0{color:#8ccbfa}",
    ".plot .t1{color:#d9b3ff}",
    ".plot .t2{color:#8ceda6}",
    ".plot .t3{color:#fcbf73}",
    ".plot text{fill:var(--ink);font-size:11px;\
     font-family:system-ui,sans-serif}",
    ".plot .ylab{text-anchor:end}",
    ".plot .xlab{text-anchor:middle}",
    ".plot .ycap{text-anchor:start;font-size:10px;letter-spacing:.05em;\
     text-transform:uppercase}",
    ".legend{display:flex;gap:1.2rem;color:var(--dim);font-size:.8rem;\
     padding:.1rem 0 .8rem}",
    ".plotwrap .legend{color:var(--ink)}",
    ".legend i{display:inline-block;width:18px;height:0;\
     border-top-width:2px;border-top-style:solid;vertical-align:middle;\
     margin-right:.4rem}",
    // HERE AND NOT IN random.html's OWN RULES, where it was: this page has
    // notes under its charts too, and with no rule they were set as body
    // text, as loud as the paragraph they are a footnote to.
    ".note{color:var(--dim);font-size:.85rem;max-width:68ch}",
    // A counter whose counts do not scatter as a tube's do is the one note on
    // the page that is a warning, and it is set as one.
    ".note.warn{color:var(--warn)}",
    ".about{background:var(--card);border:1px solid var(--line);\
     border-radius:10px;padding:1.2rem 1.4rem;margin-top:2.6rem}",
    ".about h3{margin:0 0 .4rem;font-size:1.05rem}",
    ".about p{margin:.4rem 0;max-width:62ch}",
    ".about pre{background:var(--bg);border:1px solid var(--line);\
     border-radius:6px;padding:.6rem .8rem;overflow-x:auto;font-size:.82rem}",
    ".windows{display:grid;gap:.7rem;margin:.9rem 0 0;padding:0;\
     list-style:none;grid-template-columns:repeat(auto-fit,minmax(190px,1fr))}",
    ".windows li{border-left:2px solid var(--accent);padding-left:.7rem}",
    ".windows b{display:block;font-size:1.05rem}",
    ".windows span{color:var(--dim);font-size:.85rem}",
    "table{border-collapse:collapse;width:100%;font-size:.86rem;\
     font-variant-numeric:tabular-nums;background:var(--card);\
     border:1px solid var(--line);border-radius:10px;overflow:hidden}",
    "th{text-align:left;font-weight:600;color:var(--dim);font-size:.76rem;\
     text-transform:uppercase;letter-spacing:.04em}",
    "th,td{padding:.36rem .7rem;border-bottom:1px solid var(--line)}",
    "tbody tr:last-child td{border-bottom:0}",
    "td:not(:first-child),th:not(:first-child){text-align:right}",
    ".more{margin:.6rem 0 0;font-size:.85rem}",
    ".more a{color:var(--accent)}",
    ".tablewrap{overflow-x:auto}",
    "footer{color:var(--dim);font-size:.82rem;margin-top:3rem;\
     border-top:1px solid var(--line);padding-top:1rem}",
    "code{background:var(--card);padding:.1rem .3rem;border-radius:4px}",
];

// -------------------------------------------------------------- index.html ---

/// One self-contained page: no scripts, no fetches, no web fonts.
#[allow(clippy::too_many_arguments)]
pub fn render_html(
    counters: &BTreeMap<String, Counter>,
    sites: &[(String, f64, String)],
    cpm_per_usvh: f64,
    title: &str,
    shots: &BTreeMap<String, String>,
    // `randoms`: one audit page per counter that has emissions, by serial.
    randoms: &BTreeMap<String, String>,
    // The merged record, when the directory has one. Read by the caller
    // rather than here, because this function is handed summaries and not a
    // directory -- which is what lets a test render a page from nothing but
    // structs.
    merge: Option<&Merged>,
) -> String {
    // The lede links the first, because the paragraph is about the idea
    // rather than about any one tube. Each counter's own section links its
    // own page below.
    let random_link = randoms.values().next().map(|s| s.as_str());
    let when = |t: f64| clock::format(t, "%Y-%m-%d %H:%M");
    let mut out = page_head(title, &[]);
    macro_rules! a {
        ($($arg:tt)*) => { out.push(format!($($arg)*)) };
    }
    a!("<h1>{}</h1>", esc(title));
    a!(
        "<p class=\"sub\">{} &middot; generated {} by radbeeper {} &middot; tube factor {} CPM per &micro;Sv/h</p>",
        esc(TAGLINE),
        esc(&when(now())),
        VERSION,
        f(1, cpm_per_usvh)
    );
    a!(
        "<p class=\"lede\">A <strong>GQ GMC-320 Plus</strong> Geiger&ndash;M&uuml;ller \
         counter, plugged into a machine running <strong>Alpine Linux</strong> \
         &mdash; or <strong><a href=\"https://github.com/vonglurt/copal\">Copal\
         </a></strong>, its distillation, which carries this as a stage and \
         installs the <code>linux-lts</code> kernel package the counter needs to \
         be seen at all &mdash; as a USB serial device, here shared into a \
         virtual machine over USB pass-through. RadBeeper reads the counter, logs it to tab-separated \
         files, and <strong>this page is regenerated from those files by a \
         GitHub Action</strong> on every push. The whole of it is forkable: copy \
         your own logs into <code>logs/</code> and you get a page like this \
         one. <a href=\"{}\">Source and instructions</a>.{}</p>",
        HOMEPAGE,
        match random_link {
            Some(l) => format!(" <a href=\"{}\">Where the random comes from</a>.", esc(l)),
            None => String::new(),
        }
    );

    if counters.is_empty() {
        a!("<p>No logs found. Put <code>cpm-&lt;serial&gt;-YYYY-MM.tsv</code> \
            files beside this page and run <code>radbeeper export</code>.</p>");
    }
    // BOTH TUBES, BEFORE EITHER OF THEM. With one counter this is not drawn
    // at all; with two it is the first thing on the page, because the pair is
    // the measurement and the individual tubes are how it was arrived at.
    if let Some(t) = together(counters, cpm_per_usvh) {
        a!("<h2>Both counters</h2>");
        a!("<div class=\"cards\">");
        let card = |k: &str, v: &str, n: &str| {
            format!(
                "<div class=\"card\"><div class=\"k\">{}</div><div class=\"v\">{}</div>{}</div>",
                esc(k),
                esc(v),
                if n.is_empty() { String::new() } else { format!("<div class=\"n\">{}</div>", esc(n)) }
            )
        };
        out.push(card(
            "Mean, together",
            &format!("{} CPM", f(1, t.cpm)),
            &format!("{} uSv/h", f(3, t.usvh)),
        ));
        out.push(card(
            "Precision",
            // THE CHARACTER, NOT THE ENTITY. `card` escapes its value, so
            // "&plusmn;" arrives on the page as those nine letters. The
            // document is utf-8 and has been since the first line of it.
            &format!("\u{b1}{} CPM", f(1, t.sigma)),
            &format!("{}% of the mean", f(2, 100.0 * t.sigma / pymax(t.cpm, 1e-9))),
        ));
        out.push(card(
            "Arrivals behind it",
            &commas(t.counts),
            &format!("over {} tube-hours", f(1, t.seconds / 3600.0)),
        ));
        out.push(match &t.worst {
            Some((z, _, _)) => card(
                "Do they agree?",
                agreement(*z),
                &format!("widest gap {} sigma", f(1, *z)),
            ),
            None => card("Do they agree?", "--", "not enough counts yet"),
        });
        a!("</div>");
        a!(
            "<p class=\"note\">Two tubes watching one room are two measurements of \
             one number: they do <strong>not</strong> double the dose &mdash; what \
             doubles is the evidence. The mean above is counts-weighted across \
             {} tubes, and the precision is all a second counter buys: arrivals \
             are Poisson, so N of them are known to 1/&radic;N and twice the \
             counts is a factor of &radic;2 better. The agreement is the one \
             question a second instrument exists to answer &mdash; identical \
             tubes in one room should sit within about two sigma of each other, \
             and a gap that keeps growing is the tubes differing, not the room \
             being interesting.</p>",
            t.tubes
        );
        let series: Vec<(String, Vec<(f64, f64, Option<f64>)>)> = counters
            .iter()
            .map(|(serial, c)| (serial.clone(), hour_series(c)))
            .collect();
        let plot = svg_overlay(&series);
        if !plot.is_empty() {
            a!("<div class=\"plotwrap\">{}</div>", plot);
            a!("<p class=\"note\">Every counter's hourly mean, one colour each. \
                Two tubes in one room draw the same shape; where they stop being \
                parallel is where something is wrong with a tube, a cable or a \
                pass-through, and no table of averages shows that as quickly.</p>");
        }
    }

    // ---- the merged record, between the pair and the tubes -------------
    //
    // WHERE IT SITS AND WHY. "Both counters" above is arithmetic done HERE,
    // on the rounded per-counter totals; this is arithmetic done at the time,
    // by the process that held the ports, and written down at full precision.
    // The two should agree, and where they do not the merged file is the one
    // that was there. It also carries the one fact the per-counter files
    // cannot hold between them, which is the interleave.
    if let Some(m) = merge {
        a!("<h2>The merged record</h2>");
        a!("<div class=\"cards\">");
        let card = |k: &str, v: &str, n: &str| {
            format!(
                "<div class=\"card\"><div class=\"k\">{}</div><div class=\"v\">{}</div>{}</div>",
                esc(k),
                esc(v),
                if n.is_empty() { String::new() } else { format!("<div class=\"n\">{}</div>", esc(n)) }
            )
        };
        out.push(card(
            "The room",
            &format!("{} CPM", f(3, m.cpm)),
            &format!("\u{b1}{} CPM \u{b7} {} uSv/h", f(3, m.sigma), f(4, m.usvh)),
        ));
        out.push(card(
            "Raw arrivals",
            &commas(m.counts),
            &format!(
                "{} tube-hours over {} hours of room",
                f(2, m.tube_seconds / 3600.0),
                f(2, m.seconds / 3600.0)
            ),
        ));
        out.push(match m.interleave {
            Some(g) => card(
                "Interleave",
                &format!("{} s", f(3, g)),
                &format!(
                    "{}% of what {} tubes could manage",
                    f(0, 100.0 * analysis::interleave_quality(g, m.tubes)),
                    m.tubes
                ),
            ),
            None => card("Interleave", "--", "one tube has nothing to interleave with"),
        });
        out.push(card(
            "Merged rows",
            &commas(m.rows as i64),
            &match (m.first, m.last) {
                (Some(a), Some(b)) => format!("{} to {}", when(a), when(b)),
                _ => String::new(),
            },
        ));
        a!("</div>");
        a!(
            "<p class=\"note\">Every counter keeps its own file and nothing is \
             ever merged into it &mdash; a row that blended two instruments \
             could not be taken apart again, and whether the two agree is the \
             one question a second tube exists to answer. So the merge is a \
             file of its own, <code>cpm-merged-YYYY-MM.tsv</code>, written \
             beside them as the counters are read. It carries both halves of \
             every interval: the <strong>raw</strong> arrivals as integers, \
             with the tube-seconds behind them and a per-tube breakdown, and \
             the <strong>merged</strong> rate of the room &mdash; counts over \
             tube-seconds, which is the mean the tubes agree on and emphatically \
             not their sum. Its numbers are written so that reading them back \
             gives the same number: the per-counter files round to a tenth of a \
             CPM, and this one does not.</p>"
        );
        a!(
            "<p class=\"note\">The <strong>interleave</strong> is the fact no \
             per-counter file can hold. Each tube has its own clock and its own \
             phase and none can be steered, so the gap between one tube\u{2019}s \
             sample and the next tube\u{2019}s is whatever it is &mdash; and the \
             ideal is 1/n of a second, not half of one. Near it, the tubes are \
             taking turns and the pair resolves time n times as finely as one \
             of them could. Near zero they are firing together, which still \
             multiplies the counts and still buys the precision above, and adds \
             no time resolution at all.</p>"
        );
        if !m.latest.is_empty() {
            a!("<h3>The last merged rows</h3>");
            a!("<div class=\"tablewrap\"><table><thead><tr>");
            for h in ["Time", "Tubes", "Interleave", "Raw counts", "Room s",
                      "Tube s", "Room CPM", "Arrivals/s", "CPM 30s"] {
                a!("<th>{}</th>", esc(h));
            }
            a!("</tr></thead><tbody>");
            for (_, cells) in m.latest.iter().rev() {
                a!("<tr>");
                // RAW AND MERGED IN ONE ROW, side by side and labelled, which
                // is the only way to see that they are two readings of the
                // same seconds rather than two different measurements.
                for (i, places) in [
                    (0usize, usize::MAX), (1, 0), (2, 3), (3, 0), (4, 0),
                    (5, 0), (6, 3), (7, 3), (8, 3),
                ] {
                    let raw = cells.get(i).map(String::as_str).unwrap_or("");
                    let text = if places == usize::MAX {
                        raw.replace('T', " ")
                    } else if raw.is_empty() {
                        "\u{2014}".to_string()
                    } else {
                        match float_cell(raw) {
                            // cps is per tube-second; a reader wants it a
                            // minute at a time, as everything else here is.
                            Some(v) if i == 6 => f(places, v * 60.0),
                            Some(v) => f(places, v),
                            None => raw.to_string(),
                        }
                    };
                    a!("<td>{}</td>", esc(&text));
                }
                a!("</tr>");
            }
            a!("</tbody></table></div>");
        }
    }

    for (serial, c) in counters {
        let at = match c.last {
            Some(l) if l != 0.0 => l,
            _ => now(),
        };
        let here = log::site_at(serial, at, sites);
        a!("<h2>Counter {}</h2>", esc(serial));
        a!("<div class=\"cards\">");
        let card = |k: &str, v: &str, n: &str| {
            format!(
                "<div class=\"card\"><div class=\"k\">{}</div><div class=\"v\">{}</div>{}</div>",
                esc(k),
                esc(v),
                if n.is_empty() { String::new() } else { format!("<div class=\"n\">{}</div>", esc(n)) }
            )
        };
        out.push(card("Mean", &format!("{} CPM", f(1, c.cpm)), &format!("{} uSv/h", f(3, c.usvh))));
        // THE PEAK KEEPS ITS NUMBER, AND SAYS WHAT IT IS. See `isolated_peak`.
        let alone = isolated_peak(c);
        out.push(match c.peak {
            None => card("Highest 3s peak", "--", ""),
            Some(p) => card(
                "Highest 3s peak",
                &format!("{} CPM", f(0, p)),
                &format!(
                    "{} uSv/h{}",
                    f(3, p / cpm_per_usvh),
                    if alone.is_some() { " \u{b7} one row, alone" } else { "" }
                ),
            ),
        });
        out.push(card(
            "Rows",
            &commas(c.rows as i64),
            &format!("{} hours counted", f(1, c.seconds / 3600.0)),
        ));
        let stamp = |t: Option<f64>| match t {
            Some(t) if t != 0.0 => when(t),
            _ => "--".to_string(),
        };
        out.push(card("Covering", &stamp(c.first), &format!("to {}", stamp(c.last))));
        // DOES IT COUNT LIKE A TUBE? See `counting`. A card, because it is a
        // property of the counter as much as its mean is, and two counters
        // side by side are compared card by card.
        let tube = counting(c);
        out.push(match tube {
            None => card(
                "Counting",
                "--",
                &format!("fewer than {} full hours yet", SCATTER_LEAST_HOURS),
            ),
            Some((median, under, hours)) => card(
                "Counting",
                if median < SCATTER_POISSON { "Poisson-like" } else { "bursty" },
                &format!(
                    "dispersion {} \u{b7} {}% of {} hours under {}",
                    f(2, median),
                    f(0, 100.0 * under as f64 / hours as f64),
                    hours,
                    f(1, SCATTER_POISSON)
                ),
            ),
        });
        if let Some(name) = here {
            out.push(card("Site", &name, ""));
        }
        a!("</div>");
        if let (Some((before, after)), Some(r)) = (alone, c.peak_row.as_ref()) {
            a!(
                "<p class=\"note\">The highest 3-second peak is one row on its \
                 own: {}, {} counts in {} s, {} a second, where the rows either \
                 side counted {} and {} a second. Nothing either side of it rose \
                 with it. It is shown as the counter logged it.</p>",
                clock::format(r.when, "%Y-%m-%d %H:%M:%S"),
                commas(r.counts),
                f(0, r.seconds),
                f(2, r.rate.unwrap_or(0.0)),
                f(2, before),
                f(2, after)
            );
        }
        match tube {
            Some((median, under, hours)) if median < SCATTER_POISSON => a!(
                "<p class=\"note\">Within each hour, this counter's half-minute \
                 counts scatter as much as chance makes a Geiger tube's scatter, \
                 and no more: a median dispersion of {} over {} hours, where 1 is \
                 a tube counting a steady room, and {}% of them under {}. It \
                 counts the way a Geiger tube does.</p>",
                f(2, median),
                hours,
                f(0, 100.0 * under as f64 / hours as f64),
                f(1, SCATTER_POISSON)
            ),
            Some((median, under, hours)) => a!(
                "<p class=\"note warn\">Within each hour, this counter's \
                 half-minute counts scatter {} times as much as chance allows a \
                 Geiger tube: that is the median dispersion over {} hours, where 1 \
                 is a tube counting a steady room, and only {}% of them come under \
                 {}. The counts vary far more than a tube's can by chance &mdash; \
                 look at the tube, its high voltage or its power before reading \
                 its numbers as the room.</p>",
                f(1, median),
                hours,
                f(0, 100.0 * under as f64 / hours as f64),
                f(1, SCATTER_POISSON)
            ),
            None => {}
        }

        let series = hour_series(c);
        let chart = svg_plot(&series);
        if !chart.is_empty() {
            a!("<h2>Counts per minute, by the hour</h2>");
            a!("<div class=\"plotwrap\">{}", chart);
            a!("<div class=\"legend\">\
                <span><i style=\"border-top-color:var(--trace)\"></i>\
                hourly mean</span>\
                <span><i style=\"border-top-color:var(--raised)\"></i>\
                highest 3-second peak in the hour</span>\
                <span>a break in the line is an hour with no recording</span>\
                </div></div>");
            let over = over_axis(&series);
            if !over.is_empty() {
                let listed: Vec<String> = over
                    .iter()
                    .map(|(t, p)| {
                        format!(
                            "{} CPM, the highest 3-second peak in the hour from {}",
                            commas(*p as i64),
                            when(*t)
                        )
                    })
                    .collect();
                a!(
                    "<p class=\"note\">Above the top of the chart, and marked on its \
                     edge with its value: {}. The scale is drawn to the hourly means \
                     and to the peaks that are not a decade clear of all the rest, so \
                     one hour cannot press every other into the foot of the paper. \
                     Nothing is left out: the rows are in the log as the counter \
                     wrote them.</p>",
                    listed.join("; ")
                );
            }
        }

        a!("<h2>By day</h2>");
        a!("<div class=\"tablewrap\"><table><thead><tr><th>Day</th>\
            <th>Mean CPM</th>\
            <th>&micro;Sv/h</th><th>Peak 3s CPM</th><th>Rows</th>\
            <th>Hours</th></tr></thead><tbody>");
        for (day, d) in c.days.iter().rev() {
            let cpm = if d.seconds != 0.0 { d.counts as f64 * 60.0 / d.seconds } else { 0.0 };
            a!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(day),
                f(1, cpm),
                f(3, cpm / cpm_per_usvh),
                d.peak.map(|p| f(0, p)).unwrap_or_else(|| "--".to_string()),
                d.rows,
                f(1, d.seconds / 3600.0)
            );
        }
        a!("</tbody></table></div>");

        a!("<h2>Latest rows</h2>");
        a!("<div class=\"tablewrap\"><table><thead><tr><th>Time</th>\
            <th>CPS</th><th>3s</th><th>30s</th><th>300s</th><th>Peak 3s</th>\
            <th>Source</th><th>Site</th></tr></thead><tbody>");
        for (_t, cells) in c.latest.iter().rev() {
            let cell = |i: usize| match cells.get(i) {
                Some(s) if !s.is_empty() => esc(s),
                _ => "--".to_string(),
            };
            a!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(&cells[0]),
                cell(1),
                cell(4),
                cell(5),
                cell(6),
                cell(7),
                cell(10),
                cell(11)
            );
        }
        a!("</tbody></table></div>");
        if !c.links.is_empty() {
            let links: Vec<String> = c
                .links
                .iter()
                .map(|(name, href)| format!("<a href=\"{}\">{}</a>", href, esc(name)))
                .collect();
            a!(
                "<p class=\"more\">The last {} rows of {}. Read the full chart: {} &mdash; tab-separated, one row every 30 seconds.</p>",
                c.latest.len(),
                commas(c.rows as i64),
                links.join(" &middot; ")
            );
        }
        // THIS TUBE'S OWN AUDIT PAGE. Each counter's emissions are recomputed
        // from that counter's own counts and belong to it alone, so the link
        // lives in its section rather than once at the top of the page.
        if let Some(href) = randoms.get(serial) {
            a!(
                "<p class=\"more\"><a href=\"{}\">Where this counter's random \
                 comes from</a> &mdash; every line it has emitted, with the \
                 counts behind it.</p>",
                esc(href)
            );
        }
    }

    // THE HOW-TO AND THE DATA ON ONE PAGE. Somebody arriving from a link
    // wants to know what they are looking at and how to get their own.
    a!("<section class=\"how\">");
    a!("<h2>How to use it</h2>");
    let shot = |out: &mut Vec<String>, name: &str, caption: &str| {
        if let Some(src) = shots.get(name) {
            out.push(format!(
                "<figure><img src=\"{}\" alt=\"{}\" loading=\"lazy\"><figcaption>{}</figcaption></figure>",
                esc(src),
                esc(caption),
                esc(caption)
            ));
        }
    };

    a!("<h3>What you need</h3>");
    a!("<p><b>A GQ GMC-320 Plus, plugged into a USB port, switched on.</b> \
        That is the hardware, and no amount of software substitutes for it: \
        every number on this page came off a real tube over a real serial \
        port. A <b>GMC-300</b> works too &mdash; RadBeeper tries its 57600 \
        baud as well as the 320's 115200 &mdash; and a 500 or 600 is found \
        and read, but its tube is not an M4011, so it needs its own \
        <code>--cpm-per-usvh</code>.</p>");
    a!("<ul>");
    a!("<li><b>The USB cable that came with it.</b> A charge-only cable \
        carries no data, and is indistinguishable from an empty port until \
        you try another one.</li>");
    a!("<li><b>The counter switched on.</b> Its USB-serial chip is powered \
        by the counter, not by the bus &mdash; a flat 320 enumerates as \
        nothing.</li>");
    a!("<li><b>A kernel with <code>ch341</code>.</b> The 320 Plus presents \
        as a CH340. <code>linux-lts</code> and <code>linux-rpi</code> carry \
        the driver; Alpine's <code>linux-virt</code> does not, which is the \
        commonest reason a counter that is plugged in cannot be found. \
        <a href=\"https://github.com/vonglurt/copal\">Copal</a> installs the \
        <code>linux-lts</code> Alpine package, so the case does not arise \
        there.</li>");
    a!("<li><b>Membership of <code>dialout</code>.</b> The serial node is \
        <code>root:dialout</code> and RadBeeper does not want root.</li>");
    a!("</ul>");
    a!("<p>Plugged in and working, Linux says so: <code>dmesg</code> ends \
        with <code>ch341-uart converter now attached to ttyUSB0</code> and \
        <code>/dev/ttyUSB0</code> exists. USB pass-through into a VM counts \
        &mdash; these logs came from one &mdash; provided the guest kernel \
        is one of the two that has the driver.</p>");
    a!("<p>No counter yet? <code>radbeeper --source sim watch</code> draws \
        the whole monitor against a synthetic Poisson background.</p>");

    a!("<h3>Install</h3>");
    a!("<p>One stdlib Python file. No packages, no build, nothing to compile \
        &mdash; the install is a copy.</p>");
    a!("<pre>git clone {}.git\n\
        cd radbeeper &amp;&amp; make install\n\n\
        doas adduser $USER dialout    # then log in again</pre>", HOMEPAGE);
    a!("<p>The read side is also a Rust crate, if a native binary suits the \
        machine better: <code>cargo install radbeeper</code>, or a static \
        musl build from the <a href=\"{}/releases\">releases \
        page</a> for x86_64, aarch64, armv7 or the Pi Zero's armv6. It does \
        <code>probe</code>, <code>cpm</code> and <code>watch</code>; \
        everything that writes these logs stays in the Python.</p>", HOMEPAGE);

    a!("<h3>Find the counter</h3>");
    a!("<pre>radbeeper probe</pre>");
    shot(&mut out, "probe", "radbeeper probe, against the counter these logs came from");
    a!("<p>If it finds nothing it says which of four things went wrong, because \
        they have four different fixes: no serial node at all (often a kernel \
        with no <code>ch341</code> &mdash; Alpine's <code>linux-virt</code> has \
        none, <code>linux-lts</code> does), permission on the node, something \
        that is not a GMC, or a port another reader already holds.</p>");

    a!("<h3>Watch it</h3>");
    a!("<pre>radbeeper watch</pre>");
    shot(&mut out, "watch", "the monitor: five time constants, the counts, the \
        spectrum and a line of decay-derived random");
    shot(&mut out, "watch-20s", "twenty seconds of a real session, at ten times speed");
    a!("<p>The counter's own reading is a rolling 60-second count &mdash; one \
        number with one time constant. RadBeeper counts the blips itself and \
        keeps five windows at once, each a factor of ten apart.</p>");
    a!("<ul class=\"windows\">");
    a!("<li><b>3 s</b><span>Three seconds is too short to be a measurement. \
        On a 40 CPM background it swings between 0 and 80, because at this \
        rate three seconds is two counts. Watch it to see a source come and \
        go as you move it, and do not write it down.</span></li>");
    a!("<li><b>30 s</b><span>Half a minute, and the shortest window that is a \
        count rather than a flicker. Settled enough to compare two places, \
        quick enough to follow your hands &mdash; which is why it is the \
        number in the big digits, and what <code>radbeeper cpm</code> \
        reports.</span></li>");
    a!("<li><b>300 s</b><span>Five minutes. A number worth writing \
        down.</span></li>");
    a!("<li><b>3000 s</b><span>Fifty minutes. What the background here \
        actually is, once the day's traffic through the room has averaged \
        out.</span></li>");
    a!("<li><b>30000 s</b><span>Eight hours twenty &mdash; a working day. It \
        is not a faster answer to the same question, it is the only window \
        that spans one; a shift's worth of background, against which a day \
        that was different is visible as a difference.</span></li>");
    a!("</ul>");
    a!("<p><strong>A window shows nothing until it is full</strong>, and says \
        how long it still needs. A three-second CPM built from one sample is \
        twenty times noisier than it looks, and drawing it as though it were \
        settled is how a 25 CPM background reads as 60 and somebody goes \
        hunting for a leak.</p>");
    shot(&mut out, "watch-filling", "the long window still filling, and saying so");
    a!("<h3>Is anything periodic?</h3>");
    a!("<p>The monitor also accumulates a power spectrum of the per-second \
        counts. <strong>Decay is a Poisson process and the spectrum of a \
        Poisson process is flat</strong> &mdash; so a featureless strip is the \
        good answer, and says that nothing is arriving on a schedule.</p>");
    shot(&mut out, "watch-spectrum", "the accumulating spectrum: flat is healthy");
    a!("<p>A peak is the interesting case: mains hum on the tube's supply, a \
        fan carrying a source past, a loose connector, firmware that batches \
        its reporting. In the time domain all of those look exactly like more \
        counts. Averaging successive windows is what makes a real line climb \
        out of the noise &mdash; one periodogram of a Poisson process is flat \
        in expectation and violently noisy in fact.</p>");
    a!("<p>No counter on the desk? Every command runs against a built-in \
        source, and it is a real one &mdash; radioactive decay is a Poisson \
        process, so the simulator draws Poisson samples.</p>");
    a!("<pre>radbeeper --source sim --sim-cpm 400 watch</pre>");

    a!("<h3>Random numbers out of decay</h3>");
    a!("<p>The monitor also keeps an entropy pool and prints a line of hex \
        whenever the samples have <strong>earned</strong> it. Not modelled \
        &mdash; measured: the counts coming back over the serial link are \
        measurably burstier than Poisson, so the bits per second are \
        estimated from the samples themselves and pushed to the far end of a \
        99% confidence interval before anything is emitted.</p>");
    a!("<pre>radbeeper random</pre>");
    if let Some(l) = random_link {
        a!("<p><a href=\"{}\"><strong>Where the random \
            comes from</strong></a> &mdash; the counts against the model, the \
            bits accumulating second by second, what the serial link's \
            one-second resolution costs, and every line emitted with the \
            counts behind it.</p>", esc(l));
    }

    a!("<h3>Log it</h3>");
    a!("<pre>radbeeper service</pre>");
    a!("<p>A row every 30 seconds into a dated file per counter, \
        <code>cpm-&lt;serial&gt;-YYYY-MM.tsv</code> &mdash; which is rotation \
        by construction, with no cron entry and nothing renaming a file while \
        a service appends to it. Each row carries the <strong>peak</strong> \
        every window reached since the last one, so a source that came and \
        went between two rows still leaves a trace.</p>");
    shot(&mut out, "log-output", "the log on disk, and what a row holds");
    a!("<p>Tabs are invisible, and that matters here: an <strong>empty field is \
        not a zero</strong>, it is a window that was not full yet.</p>");
    shot(&mut out, "log-tabs", "the same rows with every tab made visible");
    a!("<p>The counter also records to its own flash whether or not anything \
        is listening. <code>radbeeper backfill</code> reads that back and \
        fills the gaps &mdash; one row per slot, never over a live \
        measurement, and an hour nobody recorded stays an hour nobody \
        recorded.</p>");
    a!("<pre>radbeeper backfill</pre>");

    a!("<h3>Publish it</h3>");
    a!("<pre>radbeeper export --logs logs -o index.html</pre>");
    a!("<p>This page. Fork the repository, copy your <code>cpm-*.tsv</code> \
        into <code>logs/</code>, push, and the workflow rebuilds and commits \
        it &mdash; served by GitHub Pages with no build step. There is nothing \
        to install in the workflow: the generator is the same one file, which \
        is also why the page cannot drift from the log format.</p>");
    a!(
        "<p>MIT License &mdash; Copyright (c) 2026 Paul Richeson &middot; <a href=\"{}\">{}</a></p>",
        HOMEPAGE,
        HOMEPAGE.split_once("//").map(|(_, rest)| rest).unwrap_or(HOMEPAGE)
    );
    a!("</section>");
    a!("<footer>MIT License &mdash; Copyright (c) 2026 Paul Richeson. \
        Rows marked <code>live</code> were measured by a monitor on \
        this machine; rows marked <code>flash</code> were reconstructed from \
        the counter's own recorded history. Gaps are gaps: nothing is \
        interpolated. Built by \
        <code>radbeeper export</code>.</footer>");
    a!("</main>");
    a!("</body></html>");
    out.join("\n") + "\n"
}

// ------------------------------------------------------------- random.html ---

/// [(serial, path)] for every emission log in a directory.
pub fn random_files(directory: &Path) -> Vec<(String, PathBuf)> {
    let mut names: Vec<String> = match fs::read_dir(directory) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect(),
        Err(_) => return Vec::new(),
    };
    names.sort();
    names
        .into_iter()
        .filter(|n| n.starts_with("random-") && n.ends_with(".tsv") && n.len() >= 11)
        .map(|n| (n[7..n.len() - 4].to_string(), directory.join(&n)))
        .collect()
}

/// Per-second counts, tallied in the order each value first appeared -- the
/// order a Python `Counter` iterates in, which decides ties.
pub struct Freq {
    order: Vec<u32>,
    counts: BTreeMap<u32, usize>,
}

impl Freq {
    fn of(samples: &[u32]) -> Freq {
        let mut f = Freq { order: Vec::new(), counts: BTreeMap::new() };
        for s in samples {
            let n = f.counts.entry(*s).or_insert(0);
            if *n == 0 {
                f.order.push(*s);
            }
            *n += 1;
        }
        f
    }

    fn get(&self, k: u32) -> usize {
        self.counts.get(&k).copied().unwrap_or(0)
    }

    /// The most common value; the first seen of equals.
    fn mode(&self) -> u32 {
        let mut best = self.order[0];
        for k in &self.order {
            if self.get(*k) > self.get(best) {
                best = *k;
            }
        }
        best
    }
}

/// Everything the page says about a set of per-second counts: measured
/// first, modelled second, and the ratio between them.
pub struct Budget {
    pub n: usize,
    pub mean: f64,
    pub var: f64,
    pub dispersion: f64,
    pub pmax: f64,
    pub measured: f64,
    pub modelled: f64,
    pub ratio: f64,
    pub freq: Freq,
    pub seconds_for: Option<f64>,
    pub seconds_modelled: Option<f64>,
}

pub fn entropy_budget(samples: &[u32]) -> Option<Budget> {
    let n = samples.len();
    if n < 2 {
        return None;
    }
    let freq = Freq::of(samples);
    let total: u64 = samples.iter().map(|x| *x as u64).sum();
    let mean = total as f64 / n as f64;
    let var = py_sum(samples.iter().map(|x| pow(*x as f64 - mean, 2.0))) / (n - 1) as f64;
    let most = freq.get(freq.mode());
    let measured = entropy::mcv_min_entropy(samples);
    let modelled = entropy::poisson_min_entropy(mean);
    let bits = entropy::ENTROPY_BITS;
    Some(Budget {
        n,
        mean,
        var,
        dispersion: if mean != 0.0 { var / mean } else { 0.0 },
        pmax: most as f64 / n as f64,
        measured,
        modelled,
        ratio: if measured != 0.0 { modelled / measured } else { 0.0 },
        freq,
        seconds_for: (measured != 0.0).then(|| bits / measured),
        seconds_modelled: (modelled != 0.0).then(|| bits / modelled),
    })
}

/// Observed counts against the Poisson the model assumed, side by side, on a
/// log axis -- the interesting disagreement is in the tail.
pub fn svg_hist(freq: &Freq, lam: f64) -> String {
    let (width, height, pad_l, pad_b, pad_t, pad_r) = (1120i64, 364i64, 54i64, 44i64, 28i64, 12i64);
    let n: usize = freq.counts.values().sum();
    if n == 0 {
        return String::new();
    }
    let top = freq.counts.keys().next_back().copied().unwrap_or(0);
    let kmax = top.max(8).min(12);
    let lo = 1e-5f64;
    let hi = 1.0f64;
    let span = hi.log10() - lo.log10();
    let iw = width - pad_l - pad_r;
    let ih = height - pad_t - pad_b;
    let slot = iw as f64 / (kmax + 1) as f64;
    let bw = slot * 0.36;
    let y_of = |p: f64| pad_t as f64 + ih as f64 * (1.0 - (pymax(p, lo).log10() - lo.log10()) / span);

    let mut out = vec![format!(
        "<svg class=\"plot hist\" viewBox=\"0 0 {} {}\" width=\"100%\" \
         preserveAspectRatio=\"xMidYMid meet\" role=\"img\" aria-label=\"\
         observed counts per second against the Poisson model\">",
        width, height
    )];
    for decade in [1.0, 0.1, 0.01, 0.001, 0.0001, 0.00001] {
        let y = y_of(decade);
        out.push(format!(
            "<line class=\"grid\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
            pad_l, f(1, y), width - pad_r, f(1, y)
        ));
        out.push(format!(
            "<text class=\"ylab\" x=\"{}\" y=\"{}\">{}</text>",
            pad_l - 8,
            f(1, y + 4.0),
            if decade >= 0.001 { log::g(decade) } else { e0(decade) }
        ));
    }
    let base = y_of(lo);
    for k in 0..=kmax {
        let x = pad_l as f64 + slot * k as f64 + slot / 2.0;
        let bars = [
            (poisson_pmf(lam, k), "modelled"),
            (freq.get(k) as f64 / n as f64, "seen"),
        ];
        for (i, (p, cls)) in bars.iter().enumerate() {
            if *p <= 0.0 {
                continue;
            }
            let y = y_of(*p);
            out.push(format!(
                "<rect class=\"{}\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"/>",
                cls,
                f(1, x + (i as i64 - 1) as f64 * bw),
                f(1, y),
                f(1, bw),
                f(1, pymax(0.0, base - y))
            ));
        }
        out.push(format!(
            "<text class=\"xlab\" x=\"{}\" y=\"{}\">{}</text>",
            f(1, x),
            height - 26,
            k
        ));
    }
    // EACH CAPTION IN A LINE OF ITS OWN, clear of the numbers. They were two
    // pixels above the top label and eleven below the bottom ones, which at
    // this size of letter is on top of both.
    out.push(format!(
        "<text class=\"xcap\" x=\"{}\" y=\"{}\">counts in one second</text>",
        pad_l,
        height - 8
    ));
    out.push(format!(
        "<text class=\"ycap\" x=\"{}\" y=\"{}\">share of seconds</text>",
        pad_l - 46,
        pad_t - 14
    ));
    out.push("</svg>".to_string());
    out.concat()
}

/// Bits accumulating against seconds: measured, and what was claimed. Where
/// the measured line crosses the target is when a line is emitted.
pub fn svg_bits(samples: &[u32]) -> String {
    let want = ENTROPY_BITS;
    let (width, height, pad_l, pad_b, pad_t, pad_r) = (1120i64, 334i64, 54i64, 34i64, 28i64, 24i64);
    let n = samples.len();
    if n < 30 {
        return String::new();
    }
    let step = (n / 240).max(1);
    let mut xs: Vec<usize> = Vec::new();
    let mut meas: Vec<f64> = Vec::new();
    let mut model: Vec<f64> = Vec::new();
    let mut pool = entropy::Entropy::new(want as f64);
    for (i, x) in samples.iter().enumerate() {
        let i = i + 1;
        pool.add(*x);
        if i % step != 0 && i != n {
            continue;
        }
        xs.push(i);
        meas.push(pool.bits());
        model.push(entropy::poisson_min_entropy(pool.rate()) * i as f64);
    }
    let top = model.iter().copied().fold(model[0], |a, b| if b > a { b } else { a });
    let hi = pymax(top, want as f64) * 1.05;
    let iw = width - pad_l - pad_r;
    let ih = height - pad_t - pad_b;
    let x_of = |t: usize| pad_l as f64 + (iw * t as i64) as f64 / n as f64;
    let y_of = |v: f64| pad_t as f64 + ih as f64 * (1.0 - v / hi);
    let path = |ys: &[f64]| -> String {
        xs.iter()
            .zip(ys)
            .enumerate()
            .map(|(i, (x, y))| {
                format!("{}{} {}", if i == 0 { "M" } else { "L" }, f(1, x_of(*x)), f(1, y_of(*y)))
            })
            .collect::<Vec<_>>()
            .join(" ")
    };

    let mut out = vec![format!(
        "<svg class=\"plot bits\" viewBox=\"0 0 {} {}\" width=\"100%\" \
         preserveAspectRatio=\"xMidYMid meet\" role=\"img\" aria-label=\"\
         bits of min-entropy accumulating against seconds\">",
        width, height
    )];
    // A gridline every 64 bits is twenty-one labels on a long pool. Pick the
    // coarsest step that still leaves five or more.
    let tick = [64i64, 128, 256, 512, 1024]
        .iter()
        .copied()
        .find(|t| hi / *t as f64 <= 8.0)
        .unwrap_or(1024);
    let mut v = 0i64;
    while v as f64 <= hi {
        let y = y_of(v as f64);
        out.push(format!(
            "<line class=\"grid\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
            pad_l, f(1, y), width - pad_r, f(1, y)
        ));
        out.push(format!(
            "<text class=\"ylab\" x=\"{}\" y=\"{}\">{}</text>",
            pad_l - 8,
            f(1, y + 4.0),
            v
        ));
        v += tick;
    }
    out.push(format!(
        "<line class=\"target\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
        pad_l,
        f(1, y_of(want as f64)),
        width - pad_r,
        f(1, y_of(want as f64))
    ));
    let every = ((n / 8 / 60).max(1) * 60).max(60);
    for t in (every..=n).step_by(every) {
        out.push(format!(
            "<text class=\"xlab\" x=\"{}\" y=\"{}\">{}s</text>",
            f(1, x_of(t)),
            height - 12,
            t
        ));
    }
    out.push(format!("<path class=\"peak\" d=\"{}\"/>", path(&model)));
    out.push(format!("<path class=\"mean\" d=\"{}\"/>", path(&meas)));
    out.push(format!(
        "<text class=\"ycap\" x=\"{}\" y=\"{}\">bits</text>",
        pad_l - 46,
        pad_t - 14
    ));
    out.push("</svg>".to_string());
    out.concat()
}

/// The frame viewer, compiled in from the one copy of it.
///
/// tools/embedjs.py pastes these same characters into the Python between
/// markers, and tests/test_frames_js.py fails if the two ever drift. See the
/// header of src/frames.js for why it is done that way round.
const VIEWER_JS: &str = include_str!("frames.js");

/// A payload's text, made safe to sit inside a <script> element.
///
/// THE ONLY SEQUENCE THAT MATTERS IS `</`. Inside a <script>, the HTML parser
/// is not looking for entities -- escaping `&` or `"` here would corrupt the
/// data, since the browser hands it back verbatim -- it is looking for the
/// end of the element, which any `</` can start. Breaking that one digraph is
/// necessary and sufficient, and the viewer puts it back.
pub(crate) fn esc_payload(text: &str) -> String {
    text.replace("</", "<\\/")
}

/// The meta block the viewer reads: strings only, and none of them user HTML.
fn json_meta(serial: &str, audit: &Audit) -> String {
    format!(
        "{{\"version\":{},\"serial\":{},\"place\":{},\"fix\":{},\"summary\":{}}}",
        json_str(VERSION),
        json_str(serial),
        json_str(&audit.place),
        json_str(&audit.fix),
        json_str(&audit.summary())
    )
}

/// A JSON string literal, with the two escapes a <script> payload needs.
pub(crate) fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

const RANDOM_CSS: &[&str] = &[
    ".hist .seen{fill:var(--trace)}",
    ".hist .modelled{fill:var(--ink);opacity:.45}",
    ".bits .target{stroke:var(--raised);stroke-width:1;stroke-dasharray:4 3}",
    ".plot .xcap{text-anchor:start;font-size:10px;letter-spacing:.05em;\
     text-transform:uppercase}",
    ".ledger{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;\
     font-size:.78rem;word-break:break-all}",
    ".budget td:first-child{width:52%}",
];

/// The audit page: what the source is, what it is worth, and every line.
///
/// Written because the claim on the front page -- 256 bits out of decay --
/// is the one thing on it a reader cannot check by looking.
/// Everything the audit page needs that is not in the emission log itself.
pub struct Audit {
    /// Where the counter was, and how coarse a fix, when one was recorded.
    pub place: String,
    pub fix: String,
    /// The joined table: one row per emission, as the file and as the payload.
    pub joined: String,
    /// The frame files embedded in the page, base64, and which they were.
    pub frames: String,
    pub embedded: Vec<String>,
    /// Every emission file for this counter, for the download list.
    pub files: Vec<(String, u64)>,
    /// How many other counters this machine is logging beside this one.
    pub siblings: Vec<String>,
}

impl Audit {
    /// The line the viewer prints above itself.
    pub fn summary(&self) -> String {
        let embedded = self.embedded.len();
        let files = self.files.len();
        format!(
            "{} emission file{} on record; {} month{} of raw seconds carried in \
             this page.",
            files,
            if files == 1 { "" } else { "s" },
            embedded,
            if embedded == 1 { "" } else { "s" }
        )
    }

    /// An audit page for a counter with nothing recorded about it.
    pub fn bare() -> Audit {
        Audit {
            place: String::new(), fix: String::new(), joined: String::new(),
            frames: String::new(), embedded: Vec::new(), files: Vec::new(),
            siblings: Vec::new(),
        }
    }
}

/// `n` bytes, as a person reads them.
pub fn bytes_text(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{} MiB", f(1, n as f64 / (1024.0 * 1024.0)))
    } else if n >= 1024 {
        format!("{} KiB", f(1, n as f64 / 1024.0))
    } else {
        format!("{} B", n)
    }
}

pub fn render_random_html(serial: &str, pools: &[entropy::Emission], title: &str, index: &str,
                          audit: &Audit) -> String {
    let samples: Vec<u32> = pools.iter().flat_map(|p| p.counts.iter().copied()).collect();
    let budget = entropy_budget(&samples);
    let mut out = page_head(title, RANDOM_CSS);
    macro_rules! a {
        ($($arg:tt)*) => { out.push(format!($($arg)*)) };
    }
    a!("<h1>{}</h1>", esc(title));
    a!(
        "<p class=\"sub\">radbeeper {} &middot; counter {} &middot; {}{} &middot; generated {}</p>",
        VERSION,
        esc(serial),
        pools.len(),
        if pools.len() == 1 { " emission" } else { " emissions" },
        esc(&clock::format(now(), "%Y-%m-%d %H:%M"))
    );
    // WHERE, BEFORE HOW MUCH. A count rate without a place is half a
    // measurement: 40 CPM means one thing in a cellar and another on granite
    // at altitude, and a reader who cannot see which has been given a number
    // they cannot use. The fix is as coarse as whoever recorded it chose --
    // see `radbeeper site --precision`.
    if !audit.place.is_empty() || !audit.fix.is_empty() {
        a!("<p class=\"sub\">{}{}{}</p>",
           if audit.place.is_empty() { String::new() } else { format!("at {}", esc(&audit.place)) },
           if !audit.place.is_empty() && !audit.fix.is_empty() { " &middot; " } else { "" },
           if audit.fix.is_empty() { String::new() } else { format!("<span title=\"rounded when it was recorded, not when it was shown\">{}</span>", esc(&audit.fix)) });
    }
    a!("<p class=\"lede\">The moment a nucleus decays is not determined by \
        anything, which makes a Geiger&ndash;M&uuml;ller counter the textbook \
        hardware entropy source. What is <em>not</em> textbook is how much \
        randomness survives the journey down a serial cable, and that is what \
        this page is for. \
        <a href=\"{}\">Back to the monitor</a>.</p>", esc(index));

    // ------------------------------------------------------- the braid ---
    //
    // THE HONEST VERSION OF THE TWO-COUNTER STORY. It would be easy, and
    // wrong, to write that two tubes are pooled into one key. They are not,
    // and the reason is in the export driver: an emission is an audit trail
    // of ONE source and is recomputed from that source's own counts, so it
    // cannot be merged with another's without becoming uncheckable. What two
    // tubes actually buy is throughput and a witness, and that is what this
    // says.
    if !audit.siblings.is_empty() {
        let n = audit.siblings.len() + 1;
        a!("<h2>The braid: {} tubes, one record</h2>", n);
        a!("<p class=\"lede\"><b>Braided decay.</b> This machine is watching \
            {} independent tubes, and their seconds are brokered into one \
            interleaved record &mdash; the braid &mdash; rather than being \
            averaged into one number. Each strand stays whole and stays \
            attributable, which is what makes the arrangement worth more than \
            a second opinion.</p>", n);
        a!("<div class=\"tablewrap\"><table class=\"budget\"><tbody>");
        let rows: Vec<(String, String)> = vec![
            ("Tubes braided".into(),
             format!("<b>{}</b> &mdash; this page is {}; the others are {}",
                     n, esc(serial),
                     audit.siblings.iter().map(|s| esc(s)).collect::<Vec<_>>().join(", "))),
            ("Lines per hour".into(),
             format!("<b>{}&times;</b> a single tube. Each tube fills its own                       pool at its own rate, so {} pools reach {} bits {} times                       as often as one does", n, n, ENTROPY_BITS, n)),
            ("What the braid is".into(),
             "the <a href=\"docs/cascade.html\">cascade</a>: whole seconds, interleaved in arrival order, one tier per tube. Nothing is summed, so a second can always be traced back to the tube that counted it".into()),
            ("What it is <em>not</em>".into(),
             "<b>one key out of two tubes.</b> The digest of an emission is taken over the counts of a single tube, and deliberately: a key mixed from two sources cannot be recomputed from either one, so nobody downstream could ever check it. Independence is spent on <em>confidence</em> here, not on the bits".into()),
            ("What it buys instead".into(),
             "<b>a witness.</b> Two tubes in one room should agree, to within counting statistics. When they stop agreeing, one of them is wrong &mdash; drifting, dying, shielded, or being pointed at something &mdash; and a single tube cannot tell you that about itself at any price. The monitor prints the agreement as a z-score".into()),
        ];
        for (k, v) in &rows {
            a!("<tr><th>{}</th><td>{}</td></tr>", k, v);
        }
        a!("</tbody></table></div>");
        a!("<p class=\"note\">The catchphrase is doing real work, so it is \
            worth unpacking once: <b>a braid, not a blend.</b> A blend would \
            average the tubes and throw away which was which; the braid keeps \
            every strand separate and legible along its whole length, and \
            gets its strength from the fact that the strands were spun \
            independently.</p>");
    }

    let b = match budget {
        Some(b) => b,
        None => {
            a!("<p>No emissions recorded yet.</p>");
            a!("</main></body></html>");
            return out.join("\n");
        }
    };

    // ---------------------------------------------------------- the link ---
    a!("<h2>What the serial link gives you</h2>");
    a!("<p class=\"note\">Everything below follows from one line of the \
        protocol. <code>&lt;HEARTBEAT1&gt;&gt;</code> makes the counter send \
        <b>two bytes once per second</b>, and those two bytes are a count: \
        how many arrivals landed in that second. The device drives the clock, \
        so there is no drift between its second and ours &mdash; but there is \
        also nothing finer. <b>One integer per second is the entire raw \
        material.</b></p>");
    a!("<div class=\"tablewrap\"><table class=\"budget\"><tbody>");
    // A pool that measured nothing has no "seconds for": the Python cannot
    // print that row at all (it formats None), so there is no byte to match.
    let secs = |v: Option<f64>| v.map(|s| f(0, s)).unwrap_or_else(|| "--".to_string());
    let rows: Vec<(String, String)> = vec![
        ("Link".into(), "115200 baud &mdash; not the limit, and never has been".into()),
        ("What arrives".into(), "2 bytes per second, masked to 14 bits of count".into()),
        ("Sampling resolution".into(), "<b>1 second</b>, the finest the protocol offers".into()),
        ("Samples measured here".into(), commas(b.n as i64)),
        ("Mean".into(), format!("{} counts per second", f(3, b.mean))),
        ("Variance".into(), format!("{} &mdash; Poisson requires this to equal the mean", f(3, b.var))),
        ("Variance / mean".into(), format!("<b>{}</b>, so the arrivals are over-dispersed", f(2, b.dispersion))),
        (
            "Most common value".into(),
            format!("{} counts, in {}% of seconds", b.freq.mode(), f(1, 100.0 * b.pmax)),
        ),
        (
            "Min-entropy, measured".into(),
            format!("<b>{} bits per second</b> (SP 800-90B, 99% bound)", f(3, b.measured)),
        ),
        (
            "Min-entropy, Poisson model".into(),
            format!("{} bits per second &mdash; {}&times; too generous", f(3, b.modelled), f(1, b.ratio)),
        ),
        (
            format!("Seconds for {} bits", ENTROPY_BITS),
            format!(
                "<b>{} s</b> measured, against {} s the model would have claimed",
                secs(b.seconds_for),
                secs(b.seconds_modelled)
            ),
        ),
    ];
    for (k, v) in rows {
        a!("<tr><td>{}</td><td>{}</td></tr>", k, v);
    }
    a!("</tbody></table></div>");

    // ------------------------------------------------- what it is not ---
    a!("<h2>Why the spectrum contributes nothing</h2>");
    a!("<p class=\"note\">The monitor accumulates a power spectrum of the same \
        per-second counts, and it would be easy to think the bits come partly \
        from there. They do not, and cannot. The FFT is a <b>deterministic \
        function</b> of the samples, and for any deterministic \
        <i>f</i>, H<sub>&infin;</sub>(<i>f</i>(X)) &le; H<sub>&infin;</sub>(X): \
        a transform moves information about, it does not make any. Worse, \
        these coefficients come from a mean-subtracted, Hann-tapered window, \
        so neighbouring bins are correlated by construction &mdash; bits \
        pulled from them would look beautiful and carry less than they \
        appear to. <b>The entropy is in the counts. The spectrum is a \
        view of them</b>, used as a health check: a peak means something \
        periodic is contaminating the arrivals, and the emission is marked \
        suspect.</p>");

    // --------------------------------------------------- the distribution ---
    a!("<h2>The counts, against the model that was assumed</h2>");
    a!("<div class=\"plotwrap\">");
    out.push(svg_hist(&b.freq, b.mean));
    // THE KEY IS INSIDE THE PANEL, as the monitor page's is: its swatches are
    // the chart's own colours, and those are chosen for the dark paper.
    a!("<div class=\"legend\"><span><i style=\"border-color:var(--trace)\"></i>\
        observed</span><span><i style=\"border-color:var(--ink)\"></i>\
        Poisson at the same mean</span></div>");
    a!("</div>");
    // Only bins the model expected to see AT ALL. The ratio at k=10 is six
    // figures, which is arithmetic on a denominator of nothing.
    let mut worst: Option<(u32, f64)> = None;
    for (k, count) in b.freq.counts.iter() {
        if *k < 3 {
            continue;
        }
        let o = *count as f64 / b.n as f64;
        let e = poisson_pmf(b.mean, *k);
        if e * b.n as f64 >= 1.0 {
            let r = o / e;
            if worst.map(|w| r > w.1).unwrap_or(true) {
                worst = Some((*k, r));
            }
        }
    }
    let empty = 100.0
        * (b.freq.get(0) as f64 / b.n as f64 / pymax(poisson_pmf(b.mean, 0), 1e-12) - 1.0);
    a!(
        "<p class=\"note\">Empty seconds are <b>{}% more common</b> than \
         Poisson allows, and the tail runs far past it{}. Both push in the \
         same direction: an over-dispersed distribution is piled onto its \
         mode, and the mode is exactly what min-entropy is about. That is why \
         the measured figure is smaller than the modelled one, not larger.",
        f(0, empty),
        match worst {
            Some((k, r)) => format!(
                " &mdash; {} counts in a second happens {}&times; more often \
                 than the model says it should",
                k,
                f(0, r)
            ),
            None => String::new(),
        }
    );

    // ----------------------------------------------------- accumulation ---
    let chart = svg_bits(&samples);
    if !chart.is_empty() {
        a!("<h2>How the bits accumulate</h2>");
        a!("<div class=\"plotwrap\">{}", chart);
        a!("<div class=\"legend\"><span><i style=\"border-color:var(--trace)\">\
            </i>measured</span><span><i style=\"border-color:var(--raised)\">\
            </i>Poisson model</span></div></div>");
        a!("<p class=\"note\">Every second recorded here, run as one pool. The \
            measured line is flat at first because the confidence bound has \
            nothing to say until there are about a dozen samples; it then \
            straightens as the estimate settles, and where it crosses the \
            dashed target a line is emitted. The modelled line reaches that \
            height in roughly half the time, which is precisely the error \
            this replaced &mdash; and why the pools listed below, collected \
            while the model was believed, all stop short of it.</p>");
    }

    // ------------------------------------------------------- the ceiling ---
    let lam = b.mean;
    let per_ms = if lam > 0.0 { -log_2(1.0 - (-lam * 0.001).exp()) } else { 0.0 };
    a!("<h2>What the resolution costs</h2>");
    a!(
        "<p class=\"note\">Bucketing arrivals into whole seconds throws most of \
         the randomness away, and it is worth knowing how much. If the link \
         reported the <em>time</em> of each arrival rather than a count per \
         second, the gap between two arrivals would be exponential, and \
         quantised to a millisecond it would carry about \
         <b>{} bits per arrival</b> &mdash; roughly {} bits a second at \
         this background rate, against the {} actually available. The \
         counter's protocol has no such message: <code>&lt;GETCPS&gt;&gt;</code> \
         and the heartbeat both answer with a count, never a timestamp. So \
         this is not a limit of the physics or of the tube. <b>It is the \
         cost of the interface</b>, and the honest thing is to measure what \
         gets through it rather than to claim the ceiling.</p>",
        f(1, per_ms),
        f(0, per_ms * lam),
        f(2, b.measured)
    );

    // ---------------------------------------------------------- the audit ---
    a!("<h2>Every line, and the counts behind it</h2>");
    a!("<p class=\"note\">Reproducible is not the same as predictable. Each \
        emission is SHA-256 over a label, its sequence number, the second the \
        pool opened, and the counts &mdash; all of which are here, so anyone \
        can recompute a past line and see it was not invented. That says \
        nothing whatever about the next one, which comes from decays that \
        have not happened.</p>");
    a!("<pre>radbeeper random --check {}</pre>", esc(&format!("random-{}.tsv", serial)));
    // THE BITS COLUMN IS RECOMPUTED HERE, not read out of the file. Rows
    // written before the estimator changed hold a Poisson figure.
    a!("<div class=\"tablewrap\"><table><thead><tr>\
        <th>seq</th><th>opened</th><th>s</th><th>counts/s</th>\
        <th>bits, measured</th><th>Poisson</th><th>flat</th>\
        </tr></thead><tbody>");
    let mut stale = false;
    for p in pools.iter().rev() {
        let mut when = p.time.as_str();
        if when < "2000" {
            // Written by a build that put time.monotonic() where the wall
            // clock belonged, so every such row dates itself to 1969.
            when = "not kept";
            stale = true;
        }
        let measured = entropy::mcv_min_entropy(&p.counts) * p.counts.len() as f64;
        let modelled = entropy::poisson_min_entropy(p.rate) * p.counts.len() as f64;
        a!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td><b>{}</b></td><td>{}</td><td>{}</td></tr>",
            p.seq,
            esc(when),
            p.seconds,
            f(3, p.rate),
            f(0, measured),
            f(0, modelled),
            if p.flat { "yes" } else { "<b>no</b>" }
        );
        a!("<tr><td colspan=\"7\" class=\"ledger\">{}</td></tr>", esc(&entropy::group_hex(&p.hex)));
    }
    a!("</tbody></table></div>");
    if stale {
        a!("<p class=\"note\">Rows marked <b>not kept</b> were written by a \
            build that recorded <code>time.monotonic()</code> &mdash; seconds \
            since this machine booted &mdash; where the wall clock belonged, \
            so they dated themselves to 1969. The digest used the same \
            number, so those lines still recompute; it was the label that \
            was wrong, and it is fixed. Those rows also stopped collecting on \
            the Poisson figure, which is why their measured column falls \
            short of {} &mdash; they are the evidence, not a warning.</p>", ENTROPY_BITS);
    }
    a!("<p class=\"note\"><b>Treat this as a good physical entropy source, not \
        a certified one.</b> It has not been through a statistical test \
        battery, and {} bits of measured min-entropy is a claim about the \
        samples that were seen, not a proof about the output.</p>", ENTROPY_BITS);

    // ------------------------------------------------ where the photons were ---
    a!("<h2>Where these photons were</h2>");
    a!("<p class=\"note\">A tube counts what arrives, and what arrives \
        depends on where it is standing. Granite gives more than chalk, \
        altitude gives more than sea level, and a cellar gives less than \
        either &mdash; so a count rate without a place is a number nobody \
        else can use. The place is recorded against the counter's serial \
        number <em>over time</em>, because these things get carried about: \
        a reading from last month resolves to where the counter was last \
        month, not to where it is now.</p>");
    if audit.fix.is_empty() {
        a!("<p class=\"note\">No fix has been recorded for this counter. \
            <code>radbeeper site --name \"the north window\" --at \
            51.317,0.891</code> writes one.</p>");
    }
    a!("<p class=\"note\"><b>The precision is the privacy control, and it is \
        applied on the way in.</b> A fix is rounded when it is written down, \
        not when it is displayed, so the file cannot be made to give up a \
        precision it was never told. Three decimal places &mdash; about 110 \
        m &mdash; is the default and is as fine as a fixed monitoring station \
        needs: enough to put it on a map and compare it with somebody else's, \
        not enough to knock on. One place is a town, two a district, four a \
        building, six a doorstep.</p>");

    // ----------------------------------------------------------- the viewer ---
    a!("<h2>Every second, as it was counted</h2>");
    a!("<p class=\"note\">The table below is one row per emission, joined to \
        the count log that was running at the time. Click a row to open the \
        raw seconds behind it. Drag across the chart to narrow the range, \
        drag its edges to resize, scroll to zoom.</p>");
    a!("<p class=\"note\"><b>The chain column is the point of it.</b> Every \
        emission carries <code>link = H(previous link || this key)</code>, so \
        the emissions form a hash chain: any one of them can still be \
        recomputed from its own counts, and the chain additionally says that \
        they were emitted <em>in this order</em> and that none has been taken \
        out. Per-emission integrity cannot see a deletion. The chain can. It \
        is tamper-<em>evidence</em> and not tamper-proofing &mdash; anybody \
        who can rewrite the file can recompute the whole chain &mdash; but \
        the realistic accident is a truncated copy or a log stitched back \
        together wrongly, and it catches those.</p>");
    a!("<p class=\"note\">The link is hashed <em>alongside</em> the key and \
        never into it. Folding it in would change every hex line this program \
        has ever produced and would make each one uncheckable by the \
        reference implementation, which knows nothing about chains.</p>");
    a!("<div id=\"rb-viewer\"></div>");
    a!("<script id=\"rb-meta\" type=\"application/json\">{}</script>",
       json_meta(serial, audit));
    a!("<script id=\"rb-joined\" type=\"text/tab-separated-values\">{}</script>",
       esc_payload(&audit.joined));
    a!("<script id=\"rb-frames\" type=\"text/plain\">{}</script>",
       audit.frames.trim_end());
    a!("<script>{}</script>", VIEWER_JS);

    // ------------------------------------------------------------ the .bin ---
    a!("<h2>What is in the .bin, and how to check a key by hand</h2>");
    a!("<p class=\"note\">The raw material behind every line on this page is \
        a <code>.bin</code>: each second as it was counted, one file per \
        counter per month, written beside the count log by \
        <code>service</code> and <code>watch</code>, appended to and never \
        rewritten. Where the file itself is published it is in the table at \
        the foot of this page. There is no header at the top of one. Every \
        frame carries \
        its own magic and its own lengths, so a file truncated by a full disk \
        or cut in half by a crash still reads &mdash; a reader that loses its \
        place scans forward for the next magic and carries on. A header would \
        have made the first bad byte the last readable one.</p>");
    a!("<h3>One frame</h3>");
    a!("<div class=\"tablewrap\"><table class=\"budget\"><tbody>");
    a!("<tr><th><code>RBF2</code></th><td>four bytes of magic. \
        <code>RBF1</code> is the same layout without the trailing link, \
        written before 0.5. A second magic rather than a version byte, so a \
        reader meeting the wrong one sees a frame that is simply not there, \
        instead of parsing a header it half understands and running off the \
        end of it.</td></tr>");
    a!("<tr><th>suspect</th><td>one byte: 1 when the spectrum was not flat \
        while this frame was being collected.</td></tr>");
    a!("<tr><th>seq</th><td>varint &mdash; this counter's emission \
        number.</td></tr>");
    a!("<tr><th>started</th><td>varint &mdash; whole seconds since the epoch, \
        of the <em>first</em> sample.</td></tr>");
    a!("<tr><th>n</th><td>varint &mdash; how many samples follow.</td></tr>");
    a!("<tr><th>samples</th><td><em>n</em> of them, and the ordinary second \
        is <b>one byte</b>: one second after the one before it, and the byte \
        is the count. Anything else &mdash; a gap, or a count above \
        <code>0xFD</code> &mdash; is <code>0xFE</code> and then two varints, \
        the gap in seconds and the count.</td></tr>");
    a!("<tr><th>key</th><td>varint length, then that many bytes: the 32 raw \
        bytes of the SHA-256, not the 64 characters of its hex.</td></tr>");
    a!("<tr><th>link</th><td>the same again, for the chain. An \
        <code>RBF1</code> frame has none.</td></tr>");
    a!("</tbody></table></div>");
    a!("<p class=\"note\">A varint here is LEB128: seven bits of value a \
        byte, lowest group first, the high bit set on every byte but the \
        last.</p>");
    a!("<h3>The key, and the second it is dated to</h3>");
    a!("<p class=\"note\"><b>The time is inside the key, not beside it.</b> A \
        key is one SHA-256 over a preimage carrying the label, the sequence \
        number and the second the frame started &mdash; so a frame cannot be \
        moved to another time, or renumbered, and still produce the key \
        written in it:</p>");
    a!("<pre>\"radbeeper/entropy/1\" 0x00 &lt;seq&gt; 0x00 &lt;started&gt; \
        0x00 &lt;counts&gt;</pre>");
    a!("<p class=\"note\"><code>seq</code> and <code>started</code> are \
        written out in decimal, as ASCII, and <code>started</code> is the \
        same whole second the frame records above. <code>counts</code> is one \
        hex character a second, the count in that second clamped at \
        <code>f</code>: a second with sixteen counts in it is not doing the \
        work here. The label is what stops a key ever being taken for \
        anything else this program hashes.</p>");
    a!("<p class=\"note\">The gaps are recorded but <em>not</em> hashed. Only \
        the counts go into the digest, which is why a frame keeps both &mdash; \
        the gaps are there so a reader can see where the record has \
        holes.</p>");
    a!("<p class=\"note\">To check one for yourself, take the frame out as \
        JSON and do the hash by hand. Nothing in here needs this program to \
        be trusted:</p>");
    a!("<pre>radbeeper frames export --serial &lt;serial&gt; --seq &lt;n&gt; --json &gt; frame.json");
    a!("");
    a!("python3 - &lt;&lt;'EOF'");
    a!("import json, hashlib");
    a!("f = json.load(open(\"frame.json\"))[0]");
    a!("counts = \"\".join(\"%x\" % min(c, 15) for _, c in f[\"samples\"])");
    a!("pre = (b\"radbeeper/entropy/1\\0\" + str(f[\"seq\"]).encode()");
    a!("       + b\"\\0\" + str(f[\"started\"]).encode() + b\"\\0\" + counts.encode())");
    a!("print(hashlib.sha256(pre).hexdigest() == f[\"key\"])");
    a!("EOF</pre>");
    a!("<h3>And the link</h3>");
    a!("<p class=\"note\">The chain link is a second hash, under a second \
        label, and it never touches the key:</p>");
    a!("<pre>\"radbeeper/chain/1\" || previous link || key</pre>");
    a!("<p class=\"note\">Both go in as their raw 32 bytes, not as hex text, \
        and the first frame a counter ever wrote hangs from a genesis link of \
        sixty-four zeros. <code>radbeeper frames verify</code> walks the whole \
        of it from there.</p>");

    // --------------------------------------------------------- the downloads ---
    if !audit.files.is_empty() {
        a!("<h2>Take the evidence with you</h2>");
        a!("<p class=\"note\">Nothing on this page is a summary you have to \
            take on trust. These are the files it was built from.</p>");
        a!("<div class=\"tablewrap\"><table class=\"budget\"><tbody>");
        for (name, size) in &audit.files {
            let what = if name.ends_with(".bin") {
                "the raw seconds, one byte each &mdash; open it in the viewer above, or <code>radbeeper random --frames</code>"
            } else if name.ends_with(".hex") {
                "the digits alone, one line per emission"
            } else {
                "the audit trail: every emission with the counts it came from &mdash; <code>radbeeper random --check</code> recomputes them"
            };
            a!("<tr><th><a href=\"logs/{}\">{}</a></th><td>{} &mdash; {}</td></tr>",
               esc(name), esc(name), bytes_text(*size), what);
        }
        a!("</tbody></table></div>");
        if audit.embedded.is_empty() {
            a!("<p class=\"note\">No frames are embedded in this page: the \
                viewer above is showing the summary rows only. The raw \
                seconds are in the <code>.bin</code> files.</p>");
        } else {
            a!("<p class=\"note\">{} of those are carried <em>inside</em> this \
                page, so a copy saved to a disk still audits with nothing to \
                fetch and no server to fetch it from: {}. Older months stay in \
                the files.</p>",
               audit.embedded.len(),
               audit.embedded.iter().map(|n| format!("<code>{}</code>", esc(n)))
                    .collect::<Vec<_>>().join(", "));
        }
    }

    a!("<footer>Generated by <code>radbeeper export</code> \
        {}. <a href=\"{}\">Back to the monitor</a>. \
        &middot; MIT License &mdash; Copyright (c) 2026 Paul Richeson\
        </footer>", VERSION, esc(index));
    a!("</main></body></html>");
    out.join("\n")
}

// ------------------------------------------------------------------ export ---

/// What an export wrote.
pub struct Report {
    /// The index, as the path was given.
    pub index: PathBuf,
    pub counters: usize,
    pub rows: u64,
    /// The audit pages and how many emissions each accounts for: one per
    /// counter that has any, in the order the counters are listed.
    pub randoms: Vec<(PathBuf, usize)>,
}

/// Build index.html -- and random.html beside it, when there are emissions
/// and `random_page` -- from the logs in `logs`.
///
/// The links on the page are relative to the page, so it works wherever it is
/// served from: a repository root on Pages, or a directory opened off a disk.
/// Screenshots are linked only when they are actually beside the page, so an
/// export into some other directory does not litter it with broken images.
pub fn export(
    logs: &Path,
    output: &Path,
    random_page: bool,
    cpm_per_usvh: f64,
    title: &str,
    random_output: Option<&Path>,
    frame_budget: u64,
) -> io::Result<Report> {
    let mut counters = summarise(logs, cpm_per_usvh);
    let out = path_str(output);
    let out_dir = dirname(&abspath(&out));
    for (serial, path) in log::files(logs) {
        if let Some(c) = counters.get_mut(&serial) {
            let p = path_str(&path);
            c.links.push((basename(&p).to_string(), relpath(&p, &out_dir)));
        }
    }
    let sites = log::read_sites(logs);
    let mut shots = BTreeMap::new();
    for name in SHOTS {
        let ext = if name == "watch-20s" { ".gif" } else { ".png" };
        let rel = format!("docs/screenshots/{}{}", name, ext);
        if Path::new(&join(&out_dir, &rel)).exists() {
            shots.insert(name.to_string(), rel);
        }
    }
    // The audit page, when there is anything to audit. Written first so the
    // front page only links to it if it exists.
    let randoms: Vec<(String, Vec<entropy::Emission>)> = random_files(logs)
        .into_iter()
        .map(|(serial, path)| (serial, entropy::read_emissions(&path)))
        .filter(|(_, pools)| !pools.is_empty())
        .collect();
    // ONE AUDIT PAGE PER COUNTER, NOT ONE PER MACHINE. This used to write the
    // first counter's emissions and silently drop every other tube's: with two
    // counters plugged in, half the record simply had no page and nothing said
    // so. An emission is an audit trail of ONE source and is recomputed from
    // that source's own counts, so it cannot be merged with another's either.
    //
    // The first keeps the name `random.html` -- or whatever --random-output
    // asked for -- so a page that has always been at that address still is.
    // The rest go beside it as `random-<serial>.html`.
    let mut random_pages: Vec<(String, String, usize)> = Vec::new();
    if random_page {
        let site_rows = log::read_site_rows(logs);
        let every: Vec<String> = randoms.iter().map(|(s, _)| s.clone()).collect();
        for (i, (serial, pools)) in randoms.iter().enumerate() {
            let target = if i == 0 {
                match random_output.filter(|p| !p.as_os_str().is_empty()) {
                    Some(p) => path_str(p),
                    None => join(&out_dir, "random.html"),
                }
            } else {
                join(&out_dir, &format!("random-{}.html", serial))
            };
            // The place as it was at the LAST emission, not as it is now:
            // the page describes a stretch of recording, and wherever the
            // counter has been moved to since is not where those counts were
            // taken.
            let last = pools.last().and_then(|p| clock::parse_stamp(&p.time))
                            .unwrap_or_else(now);
            let here = log::site_row_at(serial, last, &site_rows);
            let joined = audit::join(logs, serial, pools, cpm_per_usvh);
            let mut head = vec![
                format!("radbeeper {} -- counter {}", VERSION, serial),
                format!("emissions {}", pools.len()),
            ];
            if let Some(h) = here.as_ref() {
                head.push(format!("place {}", h.name));
                let fix = h.fix(log::FIX_PRECISION);
                if !fix.is_empty() {
                    head.push(format!("fix {}", fix));
                }
            }
            head.push(
                "counts is clamped at fifteen a second, as the emission log \
                 records it; the .bin frames hold it unclamped".into(),
            );
            let tsv = audit::joined_tsv(&joined, &head);
            // The table goes out as a file as well as into the page, because
            // a table somebody can only read through javascript is a table
            // they cannot check with anything else.
            let table = join(&out_dir, &format!("frames-{}.tsv", serial));
            fs::write(&table, &tsv)?;
            let embed = audit::frames_to_embed(logs, serial, frame_budget);
            let audit_data = Audit {
                place: here.as_ref().map(|h| h.name.clone()).unwrap_or_default(),
                fix: here.as_ref().map(|h| h.fix(log::FIX_PRECISION))
                         .unwrap_or_default(),
                joined: tsv,
                frames: audit::base64(&audit::frames_bytes(&embed)),
                embedded: embed.iter()
                    .map(|p| basename(&path_str(p)).to_string()).collect(),
                files: audit::downloads(logs, serial),
                siblings: every.iter().filter(|s| *s != serial).cloned().collect(),
            };
            fs::write(&target, render_random_html(serial, pools, RANDOM_TITLE,
                                                  basename(&out), &audit_data))?;
            random_pages.push((serial.clone(), target, pools.len()));
        }
    }
    let links: BTreeMap<String, String> = random_pages
        .iter()
        .map(|(serial, p, _)| (serial.clone(), relpath(p, &out_dir)))
        .collect();
    let merge = merged(logs, cpm_per_usvh);
    let html = render_html(&counters, &sites, cpm_per_usvh, title, &shots, &links,
                           merge.as_ref());
    fs::write(output, html)?;
    Ok(Report {
        index: output.to_path_buf(),
        counters: counters.len(),
        rows: counters.values().map(|c| c.rows).sum(),
        randoms: random_pages
            .into_iter()
            .map(|(_, p, n)| (PathBuf::from(p), n))
            .collect(),
    })
}

/// `radbeeper export`, as the command line runs it: the export, then the same
/// two lines the Python prints.
pub fn run(
    logs: &Path,
    output: &Path,
    random_page: bool,
    cpm_per_usvh: f64,
    title: &str,
    random_output: Option<&Path>,
    frame_budget: u64,
) -> i32 {
    match export(logs, output, random_page, cpm_per_usvh, title, random_output,
                 frame_budget) {
        Ok(r) => {
            println!(
                "radbeeper: {} -- {} counter{}, {} rows",
                r.index.display(),
                r.counters,
                if r.counters == 1 { "" } else { "s" },
                r.rows
            );
            for (p, n) in &r.randoms {
                println!(
                    "radbeeper: {} -- {} emission{}",
                    p.display(),
                    n,
                    if *n == 1 { "" } else { "s" }
                );
            }
            0
        }
        Err(e) => {
            eprintln!("radbeeper: export: {}", e);
            1
        }
    }
}

// ----------------------------------------------------------------- tests ---
#[cfg(test)]
mod tests {
    use super::*;

    /// THE MERGED RECORD SURVIVES THE ROUND TRIP: written by the service,
    /// read back by the page, and the two halves of every interval still
    /// distinguishable at the other end.
    ///
    /// The raw arrivals are integers and stay integers; the room's rate is
    /// counts over TUBE-seconds and not over the wall clock, which is the one
    /// arithmetic mistake a second instrument makes easy; and the interleave
    /// -- the fact no per-counter file can hold -- comes back as it went in.
    #[test]
    fn the_merged_record_is_written_and_read_back_whole() {
        let spans = [3.0, 30.0, 300.0];
        let dir = std::env::temp_dir()
            .join(format!("radbeeper-export-merged-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut text = log::merged_header(&spans);
        // Three rows: thirty seconds of room each, two tubes, so sixty
        // tube-seconds behind every one of them.
        for (i, counts) in [30u64, 60, 90].iter().enumerate() {
            text.push('\n');
            text.push_str(&log::merged_row(
                1_700_000_000.0 + 30.0 * i as f64,
                2,
                Some(0.5),
                *counts,
                30.0,
                60.0,
                &[Some(*counts as f64), Some(*counts as f64), None],
                Some(1.0),
                &[None, None, None],
                &[("AAA".into(), counts / 2), ("BBB".into(), counts / 2)],
                log::SRC_LIVE,
                "",
            ));
        }
        fs::write(dir.join("cpm-merged-2023-11.tsv"), text).unwrap();

        let m = merged(&dir, 100.0).expect("a merged log was written");
        assert_eq!(m.rows, 3);
        assert_eq!(m.tubes, 2);
        // RAW: every arrival, as an integer, none of them lost.
        assert_eq!(m.counts, 180);
        // Ninety seconds of room, from a hundred and eighty tube-seconds.
        assert_eq!(m.seconds, 90.0);
        assert_eq!(m.tube_seconds, 180.0);
        // MERGED: 180 arrivals over 180 tube-seconds is sixty a minute --
        // the rate of the ROOM. Over the wall clock it would read 120, which
        // is the pair reported as twice the background.
        assert!((m.cpm - 60.0).abs() < 1e-9, "{}", m.cpm);
        assert!((m.usvh - 0.6).abs() < 1e-9);
        // Poisson: 180 arrivals know the rate to 1/sqrt(180).
        assert!((m.sigma - 60.0 / 180.0f64.sqrt()).abs() < 1e-9, "{}", m.sigma);
        // INTERLEAVED: half a second, which for a pair is a perfect grid.
        assert_eq!(m.interleave, Some(0.5));
        assert!((analysis::interleave_quality(m.interleave.unwrap(), m.tubes) - 1.0).abs() < 1e-9);

        // And it is not a counter. The directory has no per-counter file in
        // it at all, so the report has nothing to double-count.
        assert!(summarise(&dir, 100.0).is_empty());
        assert!(merged(&dir.join("nowhere"), 100.0).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    /// TWO TUBES DO NOT DOUBLE THE DOSE. Two identical counters, each a
    /// thousand counts in a thousand seconds, read sixty CPM together and not
    /// a hundred and twenty -- and the counts behind that number are the sum,
    /// which is the whole of what a second tube buys.
    #[test]
    fn two_tubes_report_the_mean_rate_and_not_the_sum() {
        let mut counters = BTreeMap::new();
        for serial in ["A", "B"] {
            counters.insert(
                serial.to_string(),
                Counter {
                    serial: serial.to_string(),
                    counts: 1000,
                    seconds: 1000.0,
                    ..Counter::default()
                },
            );
        }
        let t = together(&counters, 100.0).expect("two tubes with counts");
        assert_eq!(t.tubes, 2);
        assert!((t.cpm - 60.0).abs() < 1e-9, "the mean rate, not the sum: {}", t.cpm);
        assert_eq!(t.counts, 2000, "both tubes' arrivals are behind it");
        // 60 CPM from 2000 arrivals: 60/sqrt(2000).
        assert!((t.sigma - 60.0 / 2000f64.sqrt()).abs() < 1e-9);
        // One tube alone would have had 60/sqrt(1000) -- worse by root two.
        let one = 60.0 / 1000f64.sqrt();
        assert!(t.sigma < one, "the pair is the more precise");
        assert!(((one / t.sigma) - 2f64.sqrt()).abs() < 1e-9, "by exactly root two");
    }

    /// Identical tubes agree; wildly different ones are called out. This is
    /// the one question a second instrument exists to answer.
    #[test]
    fn the_pair_is_asked_whether_it_agrees_with_itself() {
        let tube = |counts: i64| Counter { counts, seconds: 1000.0, ..Counter::default() };
        let mut same = BTreeMap::new();
        same.insert("A".to_string(), tube(1000));
        same.insert("B".to_string(), tube(1000));
        let (z, _, _) = together(&same, 100.0).unwrap().worst.unwrap();
        assert!(z < 2.0, "identical tubes agree, got {} sigma", z);
        assert_eq!(agreement(z), "they agree");

        let mut apart = BTreeMap::new();
        apart.insert("A".to_string(), tube(1000));
        apart.insert("B".to_string(), tube(4000));
        let (z, _, _) = together(&apart, 100.0).unwrap().worst.unwrap();
        assert!(z > 4.0, "four times the rate is not the same measurement");
        assert_eq!(agreement(z), "they disagree -- not the same measurement");
    }

    /// One counter is not a pair, and the section is not drawn for it.
    #[test]
    fn one_tube_is_not_asked_to_agree_with_anybody() {
        let mut one = BTreeMap::new();
        one.insert(
            "A".to_string(),
            Counter { counts: 1000, seconds: 1000.0, ..Counter::default() },
        );
        assert!(together(&one, 100.0).is_none());
        // Nor is a second tube that has recorded nothing at all.
        one.insert("B".to_string(), Counter::default());
        assert!(together(&one, 100.0).is_none());
    }

    /// The overlay needs two tubes with a line each; anything less is no
    /// picture and is left out rather than drawn empty.
    #[test]
    fn the_overlay_draws_a_line_per_tube_and_nothing_for_one() {
        let hours = |base: f64| -> Vec<(f64, f64, Option<f64>)> {
            (0..6).map(|i| (i as f64 * 3600.0, base + i as f64, None)).collect()
        };
        let pair = vec![("A".to_string(), hours(40.0)), ("B".to_string(), hours(44.0))];
        let svg = svg_overlay(&pair);
        assert!(svg.contains("<svg"), "a pair is a picture");
        assert_eq!(svg.matches("class=\"tube t").count(), 2, "one line each");
        assert!(svg.contains(">A<") && svg.contains(">B<"), "each line is named");

        assert!(svg_overlay(&pair[..1]).is_empty(), "one tube overlays nothing");
        let stub = vec![
            ("A".to_string(), hours(40.0)),
            ("B".to_string(), vec![(0.0, 40.0, None)]),
        ];
        assert!(svg_overlay(&stub).is_empty(), "a single point is not a line");
    }

    #[test]
    fn numbers_are_written_the_way_python_writes_them() {
        assert_eq!(commas(0), "0");
        assert_eq!(commas(999), "999");
        assert_eq!(commas(1000), "1,000");
        assert_eq!(commas(28544), "28,544");
        assert_eq!(commas(1234567), "1,234,567");
        assert_eq!(e0(0.0001), "1e-04");
        assert_eq!(e0(0.00001), "1e-05");
        assert_eq!(f(0, 2.5), "2", "half to even, as printf does");
        assert_eq!(f(1, 0.25), "0.2");
    }

    #[test]
    fn paths_are_worked_out_the_way_os_path_does() {
        assert_eq!(relpath("/a/b/c.tsv", "/a"), "b/c.tsv");
        assert_eq!(relpath("/a/logs/x.tsv", "/a/site"), "../logs/x.tsv");
        assert_eq!(relpath("/a", "/a"), ".");
        assert_eq!(abspath("/a/./b/../c"), "/a/c");
        assert_eq!(abspath("/"), "/");
        assert_eq!(dirname("/a/b/index.html"), "/a/b");
        assert_eq!(dirname("/index.html"), "/");
        assert_eq!(join("/", "random.html"), "/random.html");
        assert_eq!(basename("out/index.html"), "index.html");
    }

    #[test]
    fn a_tie_for_the_most_common_value_goes_to_the_first_seen() {
        assert_eq!(Freq::of(&[2, 1, 1, 2, 0]).mode(), 2);
        assert_eq!(Freq::of(&[1, 2, 2, 1]).mode(), 1);
    }

    #[test]
    fn the_compensated_sum_is_not_a_running_total() {
        let xs = [1e16, 1.0, -1e16];
        assert_eq!(py_sum(xs.iter().copied()), 1.0);
        assert_eq!(xs.iter().sum::<f64>(), 0.0);
    }

    #[test]
    fn an_axis_ceiling_is_a_round_number() {
        assert_eq!(nice_ceiling(0.0), 1.0);
        assert_eq!(nice_ceiling(37.0), 40.0);
        assert_eq!(nice_ceiling(100.0), 100.0);
        assert_eq!(nice_ceiling(101.0), 150.0);
    }

    /// Two months of midnights are sixty-odd marks in a thousand pixels, and
    /// a date at each was a smear. A dozen dates at most, a week apart on a
    /// record that long, and every other midnight still on the axis.
    #[test]
    fn a_long_record_names_a_dozen_dates_and_ticks_the_rest() {
        assert_eq!(label_every(0), 1);
        assert_eq!(label_every(12), 1);
        assert_eq!(label_every(13), 2);
        assert_eq!(label_every(66), 7);
        assert_eq!(label_every(85), 14);
        let series: Vec<(f64, f64, Option<f64>)> =
            (0..66 * 24).map(|h| (h as f64 * 3600.0, 40.0, Some(80.0))).collect();
        let svg = svg_plot(&series);
        let dates = svg.matches("class=\"xlab\"").count();
        let ticks = svg.matches("class=\"tick\"").count();
        assert_eq!(dates, 10, "a date a week");
        assert_eq!(dates + ticks, 65, "and no midnight left out");
    }

    #[test]
    fn a_gap_breaks_the_line() {
        let series = vec![
            (0.0, 40.0, Some(80.0)),
            (3600.0, 41.0, None),
            (7200.0 * 4.0, 39.0, Some(90.0)),
        ];
        let svg = svg_plot(&series);
        let mean = svg.split("class=\"mean\" d=\"").nth(1).unwrap();
        assert_eq!(mean.split('"').next().unwrap().matches('M').count(), 2);
    }

    /// Two days of hours peaking in the hundreds, and one hour at 189,720.
    fn a_month_with_one_bad_row() -> Vec<(f64, f64, Option<f64>)> {
        (0..48)
            .map(|h| {
                let peak = if h == 30 { 189_720.0 } else { 100.0 + (h % 7) as f64 * 40.0 };
                (h as f64 * 3600.0, 40.0 + (h % 3) as f64, Some(peak))
            })
            .collect()
    }

    /// ONE ROW DOES NOT SET THE PAPER, AND IS NOT HIDDEN EITHER. The scale is
    /// the decade over the rest of the record, and the row is a mark on the
    /// top edge with its number, and listed.
    #[test]
    fn a_peak_a_decade_clear_of_the_rest_is_drawn_over_the_top() {
        let series = a_month_with_one_bad_row();
        let peaks: Vec<f64> = series.iter().filter_map(|s| s.2).collect();
        assert_eq!(axis_peak(&peaks), Some(340.0));
        assert_eq!(axis_range(&series), Some((10.0, 1000.0)));
        assert_eq!(over_axis(&series), vec![(30.0 * 3600.0, 189_720.0)]);
        let svg = svg_plot(&series);
        assert!(svg.contains("class=\"over\""), "no mark on the edge");
        assert!(svg.contains(">189,720 CPM</text>"), "no number on the mark");
        assert!(!svg.contains(">10,000<"), "the scale went up to the bad row");
        // The trace is drawn up to the edge, not off the top of the paper.
        let peak = svg.split("class=\"peak\" d=\"").nth(1).unwrap().split('"').next().unwrap();
        assert!(!peak.contains(" -"), "the peak trace left the paper: {}", peak);
    }

    /// A TAIL IS KEPT; ONLY A GAP PARTS A PEAK FROM THE REST. Peaks that climb
    /// a step at a time are all the record, and a record too short to have a
    /// "rest" has nothing taken off it at all.
    #[test]
    fn a_climbing_tail_and_a_short_record_keep_every_peak() {
        let tail: Vec<f64> = (0..40).map(|i| 50.0 * 1.5f64.powi(i % 12)).collect();
        let top = tail.iter().copied().fold(0.0, f64::max);
        assert_eq!(axis_peak(&tail), Some(top));
        let short: Vec<f64> = (0..10).map(|i| if i == 3 { 1e6 } else { 100.0 }).collect();
        assert_eq!(axis_peak(&short), Some(1e6));
        // Nine hours a decade clear of the rest are more than an hour or two
        // gone wrong; the eighth gap is the last one looked at.
        let mut many: Vec<f64> = vec![100.0; 30];
        many.extend(vec![1e5; 9]);
        assert_eq!(axis_peak(&many), Some(1e5));
        assert_eq!(axis_peak(&[]), None);
    }

    fn peak_row(rate: f64, before: f64, after: f64, apart: f64) -> Counter {
        Counter {
            peak: Some(189_720.0),
            peak_row: Some(PeakRow {
                when: 1000.0,
                counts: (rate * 31.0) as i64,
                seconds: 31.0,
                rate: Some(rate),
                before: Some((1000.0 - apart, Some(before))),
                after: Some((1000.0 + apart, Some(after))),
            }),
            ..Counter::default()
        }
    }

    /// One row on its own is called one row on its own; a burst that the rows
    /// around it share, or a neighbour across a gap, is not.
    #[test]
    fn a_peak_is_isolated_only_when_the_rows_either_side_stayed_down() {
        assert_eq!(isolated_peak(&peak_row(306.677, 0.367, 0.8, 30.0)), Some((0.367, 0.8)));
        assert_eq!(isolated_peak(&peak_row(306.677, 0.367, 40.0, 30.0)), None, "the row after rose");
        assert_eq!(isolated_peak(&peak_row(306.677, 0.367, 0.8, 600.0)), None, "across a gap");
        assert_eq!(isolated_peak(&Counter::default()), None);
    }

    /// Counts drawn from a Poisson source, a row of thirty-one seconds at a
    /// time, by Knuth's method off a fixed LCG: no crate, the same every run.
    fn hour_of(rate: f64, rows: usize, burst: impl Fn(usize) -> i64, seed: &mut u64) -> Scatter {
        let mut s = Scatter::default();
        let l = (-rate * 31.0).exp();
        for i in 0..rows {
            let (mut k, mut p) = (0i64, 1.0f64);
            loop {
                *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                p *= ((*seed >> 11) as f64) / (1u64 << 53) as f64;
                if p <= l {
                    break;
                }
                k += 1;
            }
            let n = k + burst(i);
            s.rows += 1;
            s.counts += n;
            s.seconds += 31.0;
            s.q += (n * n) as f64 / 31.0;
        }
        s
    }

    /// A TUBE COUNTS LIKE A TUBE, AND A NOISY ONE DOES NOT. Poisson counts in
    /// rows of thirty-one seconds -- the length one real counter writes --
    /// come out near 1, which scaling them to thirty would not; the same with
    /// bursts thrown in every few rows comes out several times that.
    #[test]
    fn the_scatter_tells_a_tube_from_a_noisy_one() {
        let mut seed = 7u64;
        let mut honest = Counter::default();
        let mut noisy = Counter::default();
        for h in 0..30 {
            honest.scatter.insert(h, hour_of(0.23, 116, |_| 0, &mut seed));
            noisy.scatter.insert(h, hour_of(0.23, 116, |i| if i % 5 == 0 { 25 } else { 0 }, &mut seed));
        }
        let (d, under, hours) = counting(&honest).unwrap();
        assert!((0.8..1.2).contains(&d), "an honest tube came out at {}", d);
        assert_eq!(hours, 30);
        assert!(under >= 27, "only {} of 30 honest hours under 1.3", under);
        let (d, under, _) = counting(&noisy).unwrap();
        assert!(d > 3.0, "a noisy tube came out at {}", d);
        assert_eq!(under, 0);
        // Hours too thin to measure, and there is no verdict.
        let mut thin = Counter::default();
        for h in 0..30 {
            thin.scatter.insert(h, hour_of(0.23, 99, |_| 0, &mut seed));
        }
        assert_eq!(counting(&thin), None);
    }
}
