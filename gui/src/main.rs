// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Paul Richeson
// radbeeper-gui -- a window onto the counters, and nothing more than a window.
//
// WHAT THIS PROGRAM CANNOT DO, BY CONSTRUCTION: open a serial port. It has no
// code for one. Every number it shows arrives down the socket that whichever
// radbeeper holds the ports is serving, which is what makes it safe to open
// and close all day while the logging carries on underneath. Closing this
// window costs the log nothing, because this window was never writing it.
//
// WHERE THE ARITHMETIC HAPPENS, AND WHY IT IS NOT HERE. Attaching to a service
// that has been up since breakfast delivers hours of history as fast as a unix
// socket can carry it -- tens of thousands of samples, in a few milliseconds.
// Turning those into as many UI messages would wedge the event loop for as
// long as it took to drain them, and every frame drawn on the way would be
// thrown away unseen. So the feed thread owns the windows, the ladders and the
// pools, folds the history in as it arrives, and hands the interface ONE
// snapshot when it is done and one a second after that.
//
// TWO TUBES ARE TWO MEASUREMENTS OF ONE NUMBER. They do not double the dose;
// they double the evidence. Everything combined below is the MEAN across the
// tubes -- the same number one of them would report, measured from twice as
// many arrivals -- and the uncertainty printed beside it is what actually
// improves. See `mean_of` and `sigma_of`.
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget::{canvas, column, container, row, stack, text, Space};
use iced::{Color, Element, Fill, Font, Length, Rectangle, Renderer, Subscription, Theme};
use radbeeper::analysis::{
    self, answering, band, bar_seconds, fahrenheit, interleave_quality, span_words,
    temp_drum, thermo_fraction, tiers_arrivals, tiers_with, Arrival, Band, Spectrum,
    TempDrum, Tier, Trail, Windows, THERMO_HIGH_F, THERMO_LOW_F, TIERS,
};
use radbeeper::broker::{self, Client, CounterId, Event, Poll};
use radbeeper::drum::{
    pen, place, shade_of, stretches, FALL_DEPTH, FALL_HOP, FALL_LEVEL, FALL_WINDOW,
    LADDER, SHADES,
};
use radbeeper::longdrum::{self, LongRow, Paper};
use radbeeper::{clock, entropy, log};

/// A NAMED MONOSPACE, NOT `Font::MONOSPACE`. The generic family resolves
/// through fontconfig to whatever the machine calls "monospace", and on a
/// desktop with a big font collection that came out as a DOS codepage bitmap
/// face: no lowercase, no solidus, no hyphen. The port line read
/// "<box>DEV<box>TTYUSB0" and the dose read "USV<box>H". DejaVu Sans Mono is
/// on every Linux with fontconfig and covers what this window draws.
const MONO: Font = Font::with_name("DejaVu Sans Mono");

/// What this program is, for anything that outlives the window.
///
/// ON THE PANEL AND NOT ONLY IN `--help`, because a screenshot is the form
/// this program is most often seen in: the README's clip, a bug report, a
/// message to somebody asking what changed. A picture of an instrument that
/// does not say which build it is cannot be dated, and every one of those
/// questions starts with which build it is. The terminal monitor has put its
/// name in a corner since the first version; this is the same idea with the
/// version beside it.
const NAMEPLATE: &str = concat!("radbeeper ", env!("CARGO_PKG_VERSION"));

/// Samples kept for the cascade strip: half a day of three tubes.
const STRIP_KEEP: usize = 131072;


/// Columns the cascade is cut into, whatever the window's width.
///
/// Fixed, so the captions above the strip -- which are text WIDGETS, laid out
/// by the same engine as everything else -- can be given the tiers' widths as
/// fill portions and land over the right bars. The canvas stretches these
/// columns to the width it is handed.
const STRIP_COLS: usize = 240;

/// How long the cascade's vertical scale takes to forget a spike.
///
/// THE SCALE WAS BREATHING. Taking the tallest bar in view as the top means
/// every burst rescales the whole strip and every quiet second rescales it
/// back, so the bars a person is trying to read never stand still. The top
/// now rises the instant something exceeds it and sinks over half a minute,
/// which is long enough that ordinary Poisson lumpiness does not move it at
/// all.
///
/// It sinks in proportion now, and it is held by the window rather than
/// the feed, because which top is held is a choice made with a key: see
/// `ScaleMode` and `sink`.
const PEAK_TAU: f64 = 30.0;

/// How tall each band of the instrument panel is inside the one canvas.
///
/// THE WHOLE PANEL IS ONE CANVAS, dials and charts together, because only the
/// last canvas widget in a view is drawn on this renderer. Everything with
/// letters in it is a widget stacked over the top -- see `view`.
/// The dials take a fixed band at the top; the two charts share whatever the
/// window has left, three parts to two. A fixed height for those would leave a
/// band of empty grey under the table on a tall window and clip them on a
/// short one.
const CLUSTER_H: f32 = 156.0;

/// How tall the dial band actually is, given how many rows of per-tube
/// readings have to sit beside it.
///
/// THE BAND CANNOT BE A CONSTANT ONCE THE TUBE COUNT IS NOT. Nine counters is
/// two more rows of numbers than one counter, and a fixed band let them
/// overflow into the cascade's captions -- two pieces of text on top of each
/// other, which is the one thing a dense panel must never do.
fn cluster_h(tubes: usize, scale: f32) -> f32 {
    let rows = if tubes > 1 { tubes.div_ceil(5) } else { 0 };
    // THE ROWS OF PER-TUBE READINGS DO NOT SCALE. They are text at a fixed
    // size, beside the dials rather than on them, so they take the same
    // twelve pixels a row whatever the faces are doing.
    CLUSTER_H * scale + rows as f32 * 12.0
}

/// The shortest window the trail is drawn in. Under it the counts and the
/// spectrum have the panel to themselves, as they had.
const FALL_ROOM: f32 = 640.0;
/// How far above a row the next is drawn, and how far the loudest thing
/// in view rises from its own line: twelve rows. What is flat rises about
/// two, by `analysis::gain`.
const TRAIL_STEP: f32 = 2.0;
const TRAIL_REACH: f32 = 24.0;
/// A line of text laid over the chart: ten points of DejaVu Sans Mono.
const ROW_H: f32 = 13.0;
/// The ground's share of the room the two charts have between them, in
/// hundredths: with the trail on it, and with the spectrum's bars alone.
const GROUND_WITH_TRAIL: u16 = 55;
const GROUND_ALONE: u16 = 38;

/// Where each chart is on the canvas: its top and its height.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Regions {
    /// The temperature drum, when it is open: under the dials, with a line
    /// of words over its paper and the hours under it. Nothing high when
    /// it is shut.
    temp: (f32, f32),
    /// The spectrum, and the trail over it when there is one.
    ground: (f32, f32),
    /// The counts, under it.
    cascade: (f32, f32),
}

/// How much of the shared room the ground has, in hundredths.
fn ground_parts(trail: bool) -> u16 {
    if trail { GROUND_WITH_TRAIL } else { GROUND_ALONE }
}

/// The canvas under the dials, cut in two: the ground, and under it the
/// counts.
///
/// THE SPECTRUM IS OVER THE COUNTS, where it was under them. The paper
/// comes up from the counts now: the newest row is at the foot of the
/// ground, next to the counts it was made from, and the old ones go up and
/// away.
///
/// THE WIDGETS OVER THE CANVAS ARE LAID OUT BY THE SAME ARITHMETIC, and
/// have to be: a canvas cannot hold text, so every label is a widget in a
/// column stacked over it, and the column cannot be told where the canvas
/// drew. That column is the dials, a space, the spectrum's axis, the
/// counts' captions and a space: two lines of `ROW_H`, and two spaces that
/// share what is left as `ground_parts` to the rest. So the axis is under
/// the ground at exactly the height worked out here, and the counts begin
/// under it with their captions over their head, as they always were.
///
/// THE TEMPERATURE DRUM IS TAKEN OFF THE TOP FIRST, `temp` high, and the
/// two charts share what is left as they did. It is a height the window
/// worked out and the canvas was told -- `temp_room` -- because the column
/// of widgets has to be given the same number and cannot ask the canvas.
fn regions(height: f32, cluster: f32, trail: bool, temp: f32) -> Regions {
    let shared = (height - cluster - temp - 2.0 * ROW_H).max(40.0);
    let ground = shared * ground_parts(trail) as f32 / 100.0;
    let counts = cluster + temp + ground + ROW_H;
    Regions {
        temp: (cluster, temp),
        ground: (cluster + temp, ground),
        // A margin at the foot, where the readouts sit under the canvas.
        cascade: (counts, (height - counts - 2.0).max(1.0)),
    }
}


/// One thermometer in the dial band: the glass, and the reading beside it.
///
/// SMALL, AND FIXED. The temperature is the counter's own, asked twice a
/// minute; it is not what the instrument is for, so it has a corner of the
/// band and does not grow with the window as the dials do. Tall enough to
/// stand beside the big number and the five averages, and no taller, so
/// the line under those has the width to itself.
const THERMO_W: f32 = 54.0;
const THERMO_H: f32 = 108.0;
/// Where the glass is in its slot: the scale's top and its foot, from the
/// slot's top, and the middle of the tube from the slot's left.
const THERMO_TOP: f32 = 7.0;
const THERMO_FOOT: f32 = 90.0;
const THERMO_X: f32 = 9.0;

/// The slot of the `k`th thermometer of `n`, from the left, in a panel
/// `width` wide: they stand in a row against the panel's right edge.
fn thermo_slot(width: f32, k: usize, n: usize) -> Rectangle {
    Rectangle {
        x: width - (n - k.min(n)) as f32 * THERMO_W,
        y: 2.0,
        width: THERMO_W,
        height: THERMO_H,
    }
}

/// How far down its slot a thermometer's column stands for a temperature:
/// the foot of the scale at 50 F, the top at 100 F, and held at the ends.
fn thermo_level(celsius: f64) -> f32 {
    THERMO_FOOT - thermo_fraction(celsius) as f32 * (THERMO_FOOT - THERMO_TOP)
}

/// The days on the temperature drum, and the cells a day is cut into: six
/// minutes each, which is twelve of the counter's readings.
const TEMP_DAYS: usize = 10;
const TEMP_COLS: usize = 240;
/// The margins of the drum's paper: the date on the left, and on the right
/// the day's mean, both ways.
const TEMP_LEFT: f32 = 40.0;
const TEMP_RIGHT: f32 = 88.0;
/// The tallest the temperature drum is: see `temp_room`.
const TEMP_ROOM_MAX: f32 = 236.0;
/// How often the temperatures' ten days are read from the log again. What
/// arrives between is added as it arrives.
const LOG_REREAD: Duration = Duration::from_secs(300);

/// How high the temperature drum is, open, in a window `height` high whose
/// dials have `cluster` of it.
///
/// A LITTLE OVER A THIRD OF WHAT THE CHARTS HAVE, and never the larger part
/// of it: the drum is a thing somebody asked to see, and the counts and
/// the spectrum are still what the window is for. Worked out from the
/// window's own height, less what the lines over and under the panel take,
/// because the widgets and the canvas must both be given it. See `regions`.
fn temp_room(height: f32, cluster: f32) -> f32 {
    (chart_room(height, cluster) * 0.38).min(TEMP_ROOM_MAX)
}

/// What the two charts have between them in a window `height` high, as
/// near as the window can say without asking the canvas: its height less
/// the dials, the two lines of captions, and what is not the panel -- the
/// counters' line, the line under the charts, the trend's table and the
/// padding.
fn chart_room(height: f32, cluster: f32) -> f32 {
    let rest = if height >= 560.0 { 110.0 } else { 50.0 };
    (height - cluster - rest - 2.0 * ROW_H).max(0.0)
}

/// The long papers: a line a day and a line a month, over the live drum.
///
/// HOW MANY LINES EACH MAY HAVE, how far apart they are, how far the
/// loudest thing on a paper rises from its own line, and the strip at a
/// paper's head its name and its axis are written in. A LINE OF THESE IS
/// THREE OF THE LIVE DRUM'S. The live rows are two pixels apart because
/// each shares all but eight of its seconds with the last, and they read
/// as a surface; a day shares nothing with the day before, and thirty of
/// them two pixels apart are a tangle.
const DAY_LINES: usize = 30;
const MONTH_LINES: usize = 12;
const LONG_STEP: f32 = 6.0;
const LONG_REACH: f32 = 16.0;
const LONG_HEAD: f32 = 12.0;
/// The clear ground between a paper's head and its oldest line: as much as
/// the loudest thing on the paper rises, so the oldest line has the room
/// over it that every other line has, and its ink stops short of the
/// words in the head.
const LONG_CLEAR: f32 = LONG_REACH;
/// Of how many lines one has its date written at the left: a date is
/// higher than a line, and a paper with one on every line is a column of
/// dates with a drum behind it. Every third day; and every second month,
/// of which there are fewer.
fn long_dated(paper: Paper) -> usize {
    match paper {
        Paper::Day => 3,
        Paper::Month => 2,
    }
}
/// The fewest rows of room the live drum is left when it has fewer than
/// that, or none yet: a drum just attached still has its place, and the
/// papers do not jump when its first rows come.
const LIVE_LEAST: usize = 16;
/// What chance reaches on a long paper, against the 1.0 it puts in a band:
/// the pen is green under this and hot over it, as the live drum's is
/// about its own luck line. A band is a mean of the periods that share it,
/// so it scatters less than one bin of the live drum does.
const LONG_LUCK: f32 = 5.0;

/// The two ends of a paper's period axis, in seconds, longest first.
///
/// THE LONG END IS THE DATA'S OWN: the longest period a finished line of
/// the paper has. A line begins at a third of its own length -- something
/// has to come round three times before it is called a period, see
/// `longdrum::SLOWEST` -- so that is eight hours on the day paper and ten
/// days, give or take the month, on the month paper; and it is asked of
/// the lines and not written here, so the head of the paper cannot name
/// an end the lines do not reach. With no finished line yet it is the
/// third of a day, or of thirty-one. The short end is four of the
/// paper's bins: two minutes, and twenty.
fn long_ends(paper: Paper, rows: &[Option<LongRow>]) -> (f64, f64) {
    let (whole, short) = match paper {
        Paper::Day => (86400.0, 4.0 * longdrum::DAY_BIN),
        Paper::Month => (31.0 * 86400.0, 4.0 * longdrum::MONTH_BIN),
    };
    let long = rows
        .iter()
        .flatten()
        .filter(|r| r.whole)
        .filter_map(|r| r.bands.first())
        .map(|b| b.0 as f64)
        .fold(0.0f64, f64::max);
    (if long > short { long } else { whole / longdrum::SLOWEST as f64 }, short)
}

/// Where a period stands across a long paper, from nought at its longest
/// to one at its shortest, by its logarithm; None where it is off either
/// end.
fn long_place(ends: (f64, f64), period: f64) -> Option<f32> {
    let (long, short) = ends;
    // A hair over the ends, so a band that stands on one is not lost to
    // the last bit of a float.
    if !(period > 0.0) || period > long * 1.02 || period < short * 0.98 {
        return None;
    }
    Some((((long / period).ln() / (long / short).ln()) as f32).clamp(0.0, 1.0))
}

/// A period in the fewest letters: `8h`, `10d`, `20m`, to the nearest whole
/// one of the largest unit it is at least one of.
fn period_name(seconds: f64) -> String {
    for (unit, letter) in [(86400.0, "d"), (3600.0, "h"), (60.0, "m")] {
        if seconds >= unit * 0.95 {
            return format!("{:.0}{}", seconds / unit, letter);
        }
    }
    format!("{:.0}s", seconds)
}

/// The periods named along a paper's head, longest first: its two ends,
/// and between them the round ones that stand clear of both.
fn long_ticks(paper: Paper, ends: (f64, f64)) -> Vec<(f64, String)> {
    let between: &[f64] = match paper {
        Paper::Day => &[10800.0, 3600.0, 1200.0, 300.0],
        Paper::Month => &[3.0 * 86400.0, 86400.0, 21600.0, 3600.0],
    };
    let mut out = vec![(ends.0, period_name(ends.0))];
    out.extend(
        between
            .iter()
            .filter(|p| **p < ends.0 * 0.7 && **p > ends.1 * 1.4)
            .map(|p| (*p, period_name(*p))),
    );
    out.push((ends.1, period_name(ends.1)));
    out
}

/// How many lines a paper has to show: as far back as its oldest line,
/// the empty tracks between counted, the empty ones beyond it not.
fn long_have(rows: &[Option<LongRow>]) -> usize {
    rows.iter().rposition(Option::is_some).map_or(0, |k| k + 1)
}

/// How many lines the day paper and the month paper are given in a ground
/// `ground` pixels high, of the `days` and `months` they have to show,
/// over a live drum that has `live` rows.
///
/// `longdrum::share` DOES THE SHARING, in lines of the long papers: the
/// live drum's ninety-six rows are thirty-two of those. The two heads are
/// taken off the room first, so what it shares out is lines and not the
/// strips over them.
///
/// AND THEN WHAT THE LIVE DRUM IS NOT USING IS GIVEN TO THEM, before any
/// of the ground is left black. The live drum never has more than its
/// ninety-six rows, and for its first quarter of an hour it has fewer; a
/// tall ground, or a young drum, has height over it that the share kept
/// for rows that are not there. That goes to the day paper first, a line
/// at a time up to what it has, and then to the month paper. As the live
/// drum's rows come, the papers give the lines back.
fn long_lines(ground: f32, live: usize, days: usize, months: usize) -> (usize, usize) {
    let (days, months) = (days.min(DAY_LINES), months.min(MONTH_LINES));
    let head = LONG_HEAD + LONG_CLEAR;
    let heads = (days.min(1) + months.min(1)) as f32 * head;
    let room = ((ground - heads).max(0.0) / LONG_STEP) as usize;
    let whole = (FALL_DEPTH as f32 * TRAIL_STEP / LONG_STEP) as usize;
    let (_, mut day, mut month) = longdrum::share(room, whole, days, months);
    // What the live drum wants: its rows, and the reach over the oldest.
    let wants = live.clamp(LIVE_LEAST, FALL_DEPTH) as f32 * TRAIL_STEP + TRAIL_REACH;
    let mut spare = ground - wants - long_height(day) - long_height(month);
    for (lines, have) in [(&mut day, days), (&mut month, months)] {
        // A paper that was given no line has its head to pay for first.
        let first = if *lines == 0 { head } else { 0.0 };
        if have > *lines && spare >= first + LONG_STEP {
            let more = (((spare - first) / LONG_STEP) as usize).min(have - *lines);
            *lines += more;
            spare -= first + more as f32 * LONG_STEP;
        }
    }
    (day, month)
}

/// How high a long paper of `lines` lines is: its head, the clear ground
/// under that, and its lines; and nothing when it has none.
fn long_height(lines: usize) -> f32 {
    if lines == 0 { 0.0 } else { LONG_HEAD + LONG_CLEAR + lines as f32 * LONG_STEP }
}

/// The ground cut into its papers, each as its top and its height: the
/// month paper at the head, the day paper under it, and the live drum at
/// the foot with whatever is left.
///
/// TIGHT, WITH NOTHING BETWEEN THEM but the hairline each long paper has
/// along its head. THE LIVE DRUM GIVES UP HISTORY AND NOT ITS PLACE: it is
/// at the foot of the ground, on the line the spectrum stands on, as it
/// was when it had the ground to itself.
fn papers(ground: (f32, f32), day: usize, month: usize) -> [(f32, f32); 3] {
    let (top, height) = ground;
    let m = long_height(month).min(height);
    let d = long_height(day).min(height - m);
    [(top, m), (top + m, d), (top + m + d, height - m - d)]
}

/// A paper's name, at the left of its head after the period its axis
/// begins at: what a line is, how many are shown and how far back they
/// go, in as many words as `width` has room for.
fn long_words(paper: Paper, rows: &[Option<LongRow>], lines: usize, width: f32) -> String {
    let long = period_name(long_ends(paper, rows).0);
    let (what, a_line, stamp) = match paper {
        Paper::Day => ("days", "a line a day", "%d %b"),
        Paper::Month => ("months", "a line a month", "%b %Y"),
    };
    // The oldest line shown that has anything on it.
    let back = rows
        .iter()
        .take(lines)
        .rev()
        .flatten()
        .next()
        .map(|r| clock::format(r.start + 43200.0, stamp))
        .unwrap_or_default();
    let forms = [
        format!("{} \u{b7} {} \u{b7} {}, newest at the foot \u{b7} {} back to {}", long, what, a_line, lines, back),
        format!("{} \u{b7} {} \u{b7} {} \u{b7} to {}", long, what, a_line, back),
        format!("{} \u{b7} {} \u{b7} {}", long, what, a_line),
        format!("{} \u{b7} {}", long, what),
    ];
    let fits = |text: &String| text.chars().count() as f32 * 8.0 * ADVANCE <= width;
    forms.iter().find(|f| fits(f)).unwrap_or(&forms[3]).clone()
}

/// How far back the count log is read to fill what the service's replay
/// does not reach: the strip's own reach, which is longer than the longest
/// average. And how much of a break is closed up where the log's last row
/// meets the replay's first second: two minutes, which is a service
/// stopped and started again.
const FILL_REACH: f64 = 45056.0;
const FILL_JOIN: usize = 4;
/// The finest bar of the counts that a row of the log can honestly fill.
const FILL_BAR: f64 = 32.0;

/// Seconds made from the count log's thirty-second rows, for the stretch
/// before the replay begins: for each, the rate the row gives it, in counts
/// a second, and a whole count.
///
/// `bins` is the log in bins of `bin` seconds ending where the replay
/// begins, None where nobody counted. WHAT IS TRUE OF A ROW IS ITS SUM, and
/// that is all these seconds claim: the counts of a bin are dealt out over
/// its seconds as evenly as whole numbers go, so every window and every
/// bar of a bin or longer holds exactly what was counted, and nothing here
/// says in which second a count came. The bars shorter than a row are left
/// empty over this stretch: see `blank_fine`.
///
/// A BREAK IS WHERE IT STOPS. The run is the unbroken one that ends at the
/// replay -- give or take `join` bins, for a service that was stopped and
/// started -- and what is before a break is not joined on over it. With
/// more than `join` empty bins at the end there is no run at all.
fn seconds_from_log(bins: &[Option<f64>], bin: usize, join: usize) -> Vec<(f64, u32)> {
    let Some(last) = bins.iter().rposition(Option::is_some) else { return Vec::new() };
    if bins.len() - 1 - last > join {
        return Vec::new();
    }
    let first = bins[..=last].iter().rposition(Option::is_none).map_or(0, |k| k + 1);
    let mut out = Vec::with_capacity((last + 1 - first) * bin);
    for rate in bins[first..=last].iter().flatten() {
        let total = (rate * bin as f64).round().max(0.0) as usize;
        for j in 0..bin {
            let dealt = (j + 1) * total / bin - j * total / bin;
            out.push((*rate, dealt as u32));
        }
    }
    out
}

/// Empty the bars finer than a row of the log over the stretch the log
/// filled: every bar of under `FILL_BAR` seconds that begins before
/// `upto`, in the strip's own count of seconds, of which `end` is the
/// second after the newest. See `seconds_from_log`.
fn blank_fine(strip: &mut [Tier], end: i64, upto: i64) {
    let spans = analysis::bar_spans(strip, end);
    for (tier, spans) in strip.iter_mut().zip(spans) {
        if tier.seconds >= FILL_BAR {
            continue;
        }
        for (value, (from, _)) in tier.values.iter_mut().zip(spans) {
            if from < upto {
                *value = None;
            }
        }
    }
}

/// The three things that can be tucked into the dial band as a tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fold {
    Days,
    Months,
    Temp,
}

impl Fold {
    /// The two words on its tile.
    fn name(self) -> &'static str {
        match self {
            Fold::Days => "day drum",
            Fold::Months => "month drum",
            Fold::Temp => "room temp",
        }
    }
}

/// Whether a long paper is open: as it was last asked to be, or, never
/// having been asked, as it is by default.
///
/// THE DAY PAPER OPENS BY ITSELF WHEN IT HAS TWO LINES, because a line
/// with a neighbour is the first thing on it that can be read; with one
/// it is a tile. THE MONTH PAPER AND THE TEMPERATURE STAY TILES until
/// somebody opens them: a month's line is news once a month, and the
/// temperature is not what the instrument is for.
fn fold_open(what: Fold, asked: Option<bool>, have: usize) -> bool {
    have > 0
        && asked.unwrap_or(match what {
            Fold::Days => have >= 2,
            Fold::Months | Fold::Temp => false,
        })
}

/// What the readout beside the dials takes of the band's height: the big
/// number, the five averages and the line under them. The tiles go under
/// it.
const READOUT_H: f32 = 140.0;
/// A tile: the widest and the highest it is, the narrowest and the lowest
/// it is worth drawing, and the gap between two.
const TILE_W: f32 = 104.0;
const TILE_H: f32 = 84.0;
const TILE_MIN_W: f32 = 56.0;
const TILE_MIN_H: f32 = 30.0;
const TILE_GAP: f32 = 6.0;

/// Where `n` tiles go in the dial band: in a row under the readout, from
/// the right of the dials, in what the band has left there.
///
/// THE DIALS DO NOT GIVE WAY TO A TILE. A band with no room under its
/// readout -- a small window's, where the dials are at their smallest --
/// has no tiles; a narrow one has as many as fit at their narrowest, and
/// the rest are left out, the last first. What is left out is still a key
/// away.
fn tile_slots(width: f32, dials: f32, band: f32, grid: f32, n: usize) -> Vec<Rectangle> {
    let (left, top) = (dials + 6.0, READOUT_H + grid);
    let (room_w, room_h) = (width - left, band - top - 4.0);
    if n == 0 || room_h < TILE_MIN_H || room_w < TILE_MIN_W {
        return Vec::new();
    }
    let fit = (((room_w + TILE_GAP) / (TILE_MIN_W + TILE_GAP)) as usize).min(n);
    let wide = ((room_w + TILE_GAP) / fit as f32 - TILE_GAP).min(TILE_W);
    (0..fit)
        .map(|k| Rectangle {
            x: left + k as f32 * (wide + TILE_GAP),
            y: top,
            width: wide,
            height: room_h.min(TILE_H),
        })
        .collect()
}

/// What `--show` asked of one of the three: nothing, open, or a tile.
fn show_asked(what: &str, name: &str) -> Option<bool> {
    what.split(',').map(str::trim).find_map(|w| {
        if w == name {
            Some(true)
        } else if w.strip_suffix(":tile") == Some(name) {
            Some(false)
        } else {
            None
        }
    })
}


/// How far apart the drum's lines are on a paper `paper` high: the ten
/// tracks, and half a track of margin over the first and under the last.
fn temp_pitch(paper: f32) -> f32 {
    paper / (TEMP_DAYS as f32 + 1.0)
}

/// Where a line's own baseline is down the paper: today's, line 0, is the
/// lowest, a track over the foot, and yesterday's is a track over that.
fn temp_line(paper: f32, k: usize) -> f32 {
    paper - (k as f32 + 1.0) * temp_pitch(paper)
}

/// Of how many lines one has its date and its mean written: every one
/// while a track is as high as a line of words, and fewer on a paper too
/// short for that. Today's is line 0, and always has them.
fn temp_label_every(pitch: f32) -> usize {
    ((ROW_H / pitch.max(1.0)).ceil() as usize).clamp(1, TEMP_DAYS)
}

/// Which shade the pen is for a temperature `offset` tracks from the
/// drum's reference.
///
/// INSIDE ITS TRACK THE PEN IS GREEN, AND OUT OF IT IT IS HOT. The spectrum
/// drum's pen is keyed to the luck line: green for what chance does, and
/// yellow, red and white for what it does not. Here the edge of a line's
/// own track is that line. On the reference the pen is the sea green the
/// spectrum's floor is; at the edge of the track, half a track out, it is
/// the last of the greens; and beyond it, where the line is on its
/// neighbour's ground, it is yellow, then red, and white by nine tenths of
/// a track. The width follows the shade, by `drum::pen`, as it does there.
fn temp_shade(offset: f32) -> usize {
    const REST: f32 = 0.22;
    const EDGE: f32 = 0.66;
    let t = (REST + (EDGE - REST) * offset.abs() / 0.5).min(1.0);
    ((t * SHADES as f32) as usize).min(SHADES - 1)
}

/// A temperature both ways, as the panel writes it: 79.0 F and 26.1 C.
fn both_ways(celsius: f64) -> String {
    format!("{:.1}\u{b0}F {:.1}\u{b0}C", fahrenheit(celsius), celsius)
}

/// The line of words over the temperature drum: whose it is, how it is
/// laid out and what a track is worth, in as many words as `width` has
/// room for.
///
/// A TRACK IS A DIFFERENCE, so its Fahrenheit is nine fifths of its
/// Celsius and no thirty-two added. The reference is a temperature, and
/// has them.
fn temp_words(drum: &TempDrum, name: &str, width: f32) -> String {
    let track = format!(
        "one track = {:.2} \u{b0}C ({:.2} \u{b0}F)",
        drum.span,
        drum.span * 9.0 / 5.0
    );
    let whose = if name.is_empty() { "temperature".to_string() } else { format!("temperature {}", name) };
    let forms = [
        format!(
            "{} \u{b7} a line a day, today at the foot \u{b7} {} \u{b7} each line stands on {}",
            whose, track, both_ways(drum.reference)
        ),
        format!("{} \u{b7} {} \u{b7} lines on {}", whose, track, both_ways(drum.reference)),
        format!("{} \u{b7} {}", whose, track),
        track.clone(),
    ];
    let fits = |text: &String| text.chars().count() as f32 * 10.0 * ADVANCE <= width;
    forms.iter().find(|f| fits(f)).unwrap_or(&forms[3]).clone()
}

/// Which counter's temperature drum is open after a click or a key.
///
/// A CLICK ON A THERMOMETER opens its drum, and a second click on the same
/// one shuts it; a click on another's turns the paper to that one. THE KEY
/// goes round: shut, then each counter that has a temperature in turn,
/// then shut again. `have` is the counters that have given one.
fn next_open(open: Option<usize>, asked: Option<usize>, have: &[usize]) -> Option<usize> {
    match asked {
        Some(k) if open == Some(k) => None,
        Some(k) => have.contains(&k).then_some(k),
        None => match open {
            None => have.first().copied(),
            Some(k) => have.iter().copied().find(|h| *h > k),
        },
    }
}

/// The colour of a shade: the pen's temperature, as the window's own colour.
/// See `radbeeper::drum::heat`.
fn heat(shade: usize) -> Color {
    let [r, g, b] = radbeeper::drum::heat(shade);
    Color { r, g, b, a: 1.0 }
}

/// The ground the trail is drawn on: the panel's, half way to black.
fn shaded(ground: Color) -> Color {
    Color { r: ground.r * 0.5, g: ground.g * 0.5, b: ground.b * 0.5, a: 1.0 }
}

/// Where the bar under the pointer is: which tier, and which bar of it.
///
/// `x` is from the left of the strip and `width` is the strip's. The bars
/// are as wide as each other whatever tier they are in, so this is a
/// count of bars and then a walk along the tiers.
fn bar_at(strip: &[Tier], x: f32, width: f32) -> Option<(usize, usize)> {
    let total: usize = strip.iter().map(|t| t.columns).sum();
    if total == 0 || width <= 0.0 || x < 0.0 || x >= width {
        return None;
    }
    let mut bar = ((x / width * total as f32) as usize).min(total - 1);
    for (k, t) in strip.iter().enumerate() {
        if bar < t.columns {
            return Some((k, bar));
        }
        bar -= t.columns;
    }
    None
}

/// What the pointer is over, in words: when the bar was, how long it is,
/// what the trend reads there and what the bar does.
///
/// IN CPM, as every other rate on the panel is. The bar is what was
/// counted in its own seconds; the trend is that bar with its neighbours,
/// and is the one the circle is drawn on.
fn hover_words(strip: &[Tier], end: i64, shift: i64, at: (usize, usize)) -> Option<String> {
    let tier = strip.get(at.0)?;
    let bar = tier.values.get(at.1).copied().flatten();
    if tier.seconds < 1.0 {
        // The interleave: one tube's one reading, and no stretch of time.
        return Some(format!(
            "one tube's second \u{b7} {}",
            bar.map(|v| format!("{:.0} counts", v)).unwrap_or_else(|| "nothing".into())
        ));
    }
    let (from, to) = *analysis::bar_spans(strip, end).get(at.0)?.get(at.1)?;
    let trend = analysis::trend(strip).get(at.0)?.get(at.1).copied().flatten();
    let cpm = |v: Option<f64>| match v {
        Some(v) => format!("{:.1} CPM", v * 60.0),
        None => "nothing measured".to_string(),
    };
    Some(format!(
        "{} \u{b7} {}s \u{b7} trend {} \u{b7} bar {}",
        clock::format((from + shift) as f64, "%H:%M:%S"),
        (to - from).max(1),
        cpm(trend),
        cpm(bar)
    ))
}

/// One dial at its smallest: the face, the space it is given.
///
/// THE SMALLEST, NOT THE SIZE. These were fixed, and on a maximised window --
/// which is what a hero clip and a spare monitor both are -- two 126-pixel
/// dials sat in the corner of twelve hundred pixels with the whole top right
/// of the panel empty beside them. An instrument cluster that does not use
/// the glass it is given looks like a mistake, and it is one: the dials are
/// the thing being read at a glance, and at a glance is exactly when size is
/// what makes a needle legible. See `dial_scale`.
const DIAL_R: f32 = 56.0;
const DIAL_W: f32 = 126.0;
/// Measured from the top of the panel, so the readouts stacked over the face
/// land in the same place whatever the tube count. See `Chart::cluster`.
const DIAL_CY: f32 = DIAL_R + 8.0;

/// The largest the cluster is allowed to grow to.
///
/// A DIAL CAN BE TOO BIG. Past about half as much again the face stops
/// reading as an instrument on a panel and starts reading as a logo, and the
/// numbers beside it -- which are a fixed size, because they are text -- look
/// stranded next to it.
const DIAL_MAX_SCALE: f32 = 1.75;

/// The most of a window's height the instrument cluster may take.
///
/// RAISED WHEN THE VERDICT LINES WENT. Four rows came out of the bottom of
/// the panel and the dials were the thing most short of room, so they took
/// the larger share of what was freed -- a bigger face is a needle that can
/// be read at a glance across a desk, which is the entire argument for
/// drawing a dial instead of printing the number again.
const CLUSTER_SHARE: f32 = 0.34;

/// How much bigger than its minimum to draw the cluster, in this window.
///
/// TWO BUDGETS, AND THE SMALLER WINS. Width, because the dials share the top
/// band with the readout beside them and that block does not shrink: whatever
/// is left over after it has its room is what the dials may grow into.
/// Height, because a cluster that took a third of a tall window would be
/// taking it from the charts, and the charts are the instrument -- the same
/// rule that decides what goes first when there is no room at all.
///
/// Never below 1.0. The small-window layout is the one that was measured
/// against a 560x400 tile, and nothing here may make that worse.
///
/// THE THERMOMETERS STAND AT THE RIGHT OF THE READOUT, in room it mostly had
/// already: its rows are some thirty-six pixels narrower than the width
/// kept for them. The first thermometer asks the dials for the rest of its
/// slot and each one after it for a whole slot.
fn dial_scale(size: iced::Size, tubes: usize, thermos: usize) -> f32 {
    // What the readout beside the dials needs: the big number and the five
    // window rows, at the sizes they are drawn.
    const READOUT_W: f32 = 320.0;
    let faces = 2.0;
    let glass = (thermos as f32 * THERMO_W - 36.0).max(0.0);
    let spare = (size.width - 22.0 - READOUT_W - glass) / (faces * DIAL_W);
    // Rather less than a third of the height. The charts are the instrument
    // and this is taken from them, so the share is the smallest one that
    // still leaves the cluster looking like it belongs on the panel rather
    // than parked in the corner of it.
    let tall = size.height * CLUSTER_SHARE / cluster_h(tubes, 1.0);
    spare.min(tall).clamp(1.0, DIAL_MAX_SCALE)
}

/// Where the digits on the face start.
///
/// UNDER THE HUB, NOT OVER IT. The reading goes on the black face below the
/// spindle, as it does on the instruments this borrows from -- over the hub
/// it is a number with a needle rotating through it.
const DIAL_TEXT_TOP: f32 = DIAL_CY + 4.0;

/// Where the two lines naming the face go: under the bezel, not on it.
///
/// A FACE IS ROUND AND A LINE OF TEXT IS NOT. Everything drawn on the face
/// has to fit the CHORD at its own height, and the chord runs out fast below
/// the middle: forty pixels under the centre of a 56-pixel face there are 78
/// left -- and the band arcs are inside that, at 0.82 of the radius, so a
/// line only has to be 65 pixels wide before its ENDS cross them. "1s 60 30s
/// 85" did, and "3s held . 41-117" went past the bezel and out onto the
/// panel, which reads as a mistake rather than as a label.
///
/// So only the reading stays on the face, which is what a gauge face is for,
/// and everything supporting it moves to a nameplate under the bezel where
/// the width available is the whole dial's share of the row and does not
/// depend on how far down the line sits.
const DIAL_PLATE_TOP: f32 = DIAL_CY + DIAL_R + 7.0;

/// How heavy each face's needle is drawn, as a half-width in pixels.
///
/// THE TWO FACES ARE NOT THE SAME INSTRUMENT AND SHOULD NOT LOOK IT. The raw
/// face carries a needle per tube and they have to be told apart, so they are
/// drawn thin and in their own colours -- nine of them at the collected
/// needle's weight would be a black disc. The collected face carries exactly
/// one needle and it is the panel's headline: it gets a proper tapered
/// pointer, wide at the hub and sharp at the tip, which is both easier to
/// read at a glance and what the instruments this borrows from actually have.
const NEEDLE_RAW: f32 = 0.0;
const NEEDLE_HELD: f32 = 3.4;

/// The dial's scale: three decades, fixed, from 3 CPM to 3000.
///
/// A GAUGE WITH A MOVING SCALE IS NOT A GAUGE, and this one used to have one.
/// The range was picked from a list of full-scale marks by a function of the
/// CURRENT READING with no memory of the last -- so a reading sitting near a
/// boundary flipped the whole face back and forth, every band and every tick
/// jumping with it, several times a minute. The doc comment claimed the range
/// "only ever moves up a step"; nothing in the code did that, and nothing
/// could, because there was nowhere to keep what the last step had been.
///
/// A PEAK HOLD WOULD HAVE FIXED THE FLICKER AND KEPT THE PROBLEM. The needle
/// would still mean something different at two o'clock than it did at one,
/// and a dial whose angles have to be re-read after every glance is a chart
/// with extra steps.
///
/// SO THE SCALE IS FIXED, AND LOGARITHMIC BECAUSE THE QUANTITY IS. Background
/// is tens of counts a minute and a source is thousands; on a linear face the
/// only reading anybody ever takes sits in the bottom tenth. Three decades put
/// 3, 30, 300 and 3000 at nought, a third, two thirds and full -- and those
/// are the numbers the bands are already named after, so the tick marks and
/// the colours are the same statement made twice.
///
/// The floor is `BAND_ATTENUATED`: under 3 CPM the counter is reporting
/// itself rather than the room, and pegging at the bottom stop is the honest
/// picture of that.
const DIAL_FLOOR: f64 = analysis::BAND_ATTENUATED;
const DIAL_CEIL: f64 = 3000.0;

/// The window the big number is an average over, when it has one.
const HEADLINE: f64 = 30.0;

/// The window the collecting needle sits at.
///
/// THREE SECONDS, NOT ONE. One second of one tube is a handful of arrivals --
/// at background, two or three -- so a one-second needle is mostly Poisson
/// noise, and what it draws is the counting statistics rather than the room.
/// Three seconds is the shortest window the rest of the program already keeps,
/// it is what the panel's top line of figures reports, and at three times the
/// counts it is root-three steadier: a needle somebody can actually read a
/// value off, still quick enough to show a source passing under the tube.
const NEEDLE_SPAN: f64 = 3.0;

/// The window the slow pointer sits at -- the same half minute as the big
/// number, so the dial and the headline agree by construction.
const POINTER_SPAN: f64 = 30.0;

/// How long the collecting meter's three-second window is kept in arrivals.
///
/// A little more than the longest thing computed from it, so the half-minute
/// pointer has a full half minute behind it and the trim never eats a sample
/// the next tick wanted.
const RECENT_KEEP: f64 = POINTER_SPAN + 2.0;

/// How often the meters are recomputed and sent, at most.
///
/// THE SNAPSHOT IS A SECOND'S WORK AND THE NEEDLE IS NOT. Everything in a
/// Snapshot -- the cascade, three spectra, the table -- changes once a second
/// and costs a clone of all of it to send. The needle wants to MOVE, which is
/// a handful of floats, so it travels separately and twelve times as often.
///
/// And only when it has moved: see `Meters::worth_sending`. A steady reading
/// sends nothing between snapshots, which matters because this program's
/// usual home is a VM with no GPU, where every message is a full software
/// re-render of the panel.
const METER_MS: u64 = 80;

/// How long a silence means the server has gone rather than gone quiet.
///
/// Ten seconds, where a sample is due every one. It was the read timeout
/// itself until the meters wanted a twelfth of a second; now the poll is
/// short and this is counted, which is the same rule stated once instead of
/// hidden in an argument.
const ADRIFT_AFTER: Duration = Duration::from_secs(10);


/// The width the cutoff is worked out against.
///
/// A nominal figure rather than the real pixel width, so the text under the
/// panel and the bars in it agree about what is being shown whatever size the
/// window happens to be. Being a little conservative on a wide screen costs
/// nothing; disagreeing with the caption would cost the panel its credibility.
const SPECTRUM_COLS: f64 = 600.0;

/// The shortest period the overlay will draw, worked out rather than picked.
///
/// NOT TWO SECONDS, WHICH IS ONLY WHERE THE TRANSFORM STOPS. A window of W
/// seconds has a bin at every W/n, so the bins crowd towards the short-period
/// end: by two seconds a nine-hour window has sixteen thousand of them and the
/// axis has a few hundred columns to put them in. Folding twenty-seven bins
/// into one column and taking the loudest does not draw a line, it draws the
/// largest of twenty-seven draws -- high by construction and high EVERYWHERE,
/// a wall of noise across the short end that hides the thing the panel exists
/// to find.
///
/// AND NOT A ROUND NUMBER EITHER. The honest floor is wherever the SHORTEST
/// window's bins are still a bar apart, which depends on that window, on the
/// longest one (because the two set the span of the axis) and on how many
/// columns there are. It is implicit -- the floor sets the span and the span
/// sets the floor -- so it is solved by iterating, which converges in three or
/// four passes from any starting guess. A hand-picked 30s threw away a whole
/// octave the 512-second window could have shown.
fn period_floor(shortest: usize, longest: usize) -> f64 {
    let mut p = 2.0f64;
    for _ in 0..8 {
        let span = (longest as f64 / p).ln().max(1e-9);
        // Two seconds is the Nyquist limit of a one-second sample and nothing
        // is resolvable below it at any width.
        p = (shortest as f64 * span / SPECTRUM_COLS).max(2.0);
    }
    p
}

/// The shortest period THIS window can put a bar's width between.
///
/// ONE BIN, ONE BAR, which is the whole of the rule. Bins are spaced by `P/W`
/// of an e-fold at period P, so over an axis of `span` e-folds and
/// `SPECTRUM_COLS` columns that is one column when `P = W * span / columns`.
/// Shorter than that and the layer is drawing several bins per column, so it
/// stops. A long window therefore covers the long end of the axis and a short
/// one the short end -- each over the band it is actually good for, and
/// overlapping in the middle where both are.
fn layer_floor(window: usize, shortest: usize, longest: usize) -> f64 {
    let span = (longest as f64 / period_floor(shortest, longest)).ln().max(1e-9);
    (window as f64 * span / SPECTRUM_COLS).max(2.0)
}

/// The ladder's two ends, which everything above is worked out from.
///
/// OF THE WINDOWS THAT HAVE ANSWERED. The longest is nine hours, and until
/// nine hours have been counted it has nothing to draw: an axis that ran out
/// to it anyway gave the left third of the panel to a window that was not
/// there, and squeezed the two that were into what was left. So the axis
/// ends at the longest window with a spectrum in it, and grows a step when
/// the next one has its first -- to 8m 32s, then 1h 8m, then 9h 6m.
///
/// Before any has answered there is nothing drawn, and the ends are the
/// shortest window's, which is the one that will.
fn ladder_ends(layers: &[Layer]) -> (usize, usize) {
    let answered = || layers.iter().filter(|l| !l.rel.is_empty()).map(|l| l.window);
    let shortest = layers.iter().map(|l| l.window).min().unwrap_or(2);
    (
        answered().min().unwrap_or(shortest),
        answered().max().unwrap_or(shortest),
    )
}

/// Where the socket is, when it is not where it usually is.
///
/// A ONCE-SET GLOBAL, because the subscription is built from a plain function
/// pointer with nowhere to hang a captured path. One flag, read at startup,
/// never written again.
static LOGS: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// The skin, chosen once at startup: `--theme`, or what the desktop is
/// wearing. Beside LOGS and for the same reason -- there is nowhere to hang a
/// captured value on a plain function pointer.
static SKIN: std::sync::OnceLock<Skin> = std::sync::OnceLock::new();

/// Ask for the renderer that can actually work here, before anything probes.
///
/// WHAT THIS IS FIXING: eight lines of somebody else's diagnostics on every
/// start.
///
///     virtio_gpu: driver missing
///     libEGL warning: egl: failed to create dri2 screen
///
/// four times over. None of it is wrong and none of it is ours: it is Mesa's
/// gallium loader and libEGL reporting, at warning level, that this machine
/// has no GPU they can drive -- after which iced falls back to tiny-skia by
/// itself and the window comes up perfectly. But a program that prints four
/// warnings and then works is a program that looks broken, and the only way
/// to find out otherwise is to read the README.
///
/// SO DO NOT ASK THE QUESTION THAT PRODUCES THE ANSWER. The messages come out
/// of probing wgpu; iced probes wgpu because nothing told it not to; and
/// `ICED_BACKEND` is how you tell it. Setting the environment variable rather
/// than hard-coding the choice leaves `ICED_BACKEND=wgpu` working for anyone
/// who wants the GPU path back, which is the whole point of compiling both
/// renderers in.
///
/// THE TEST IS THE DRM DRIVER, not a feature probe, because every feature
/// probe is the thing that prints. A virtio GPU is this distribution's usual
/// home -- Alpine under UTM or QEMU -- and on one without virgl the host has
/// no 3D to lend: Mesa drops to llvmpipe, where wgpu either fails to start or
/// crawls. tiny-skia is both quieter and faster there. Anything else keeps
/// wgpu, so a real card is still a real card.
///
/// And the two log levels, for the case where wgpu IS tried and fails anyway:
/// then the fallback is real and still nobody needs four copies of it.
fn pick_renderer(asked: Option<&str>) {
    if std::env::var_os("EGL_LOG_LEVEL").is_none() {
        std::env::set_var("EGL_LOG_LEVEL", "fatal");
    }
    if std::env::var_os("MESA_LOG_FILE").is_none() {
        std::env::set_var("MESA_LOG_FILE", "/dev/null");
    }
    if let Some(name) = asked {
        std::env::set_var("ICED_BACKEND", name);
        return;
    }
    // Already asked for, by whoever launched us. Theirs, not ours.
    if std::env::var_os("ICED_BACKEND").is_some() {
        return;
    }
    if software_only() {
        std::env::set_var("ICED_BACKEND", "tiny-skia");
    }
}

/// Whether this machine's graphics are software whatever we ask for.
fn software_only() -> bool {
    let Ok(cards) = std::fs::read_dir("/sys/class/drm") else {
        // No DRM at all: there is nothing for wgpu to find.
        return true;
    };
    let mut saw_card = false;
    for card in cards.flatten() {
        let name = card.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("card") {
            continue;
        }
        saw_card = true;
        let driver = card.path().join("device/driver");
        let Ok(target) = std::fs::read_link(&driver) else { continue };
        let driver = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // `virtio-pci` is what the guest kernel binds; `virtio_gpu` is what
        // Mesa then says it cannot load. Either spelling is this case.
        if !driver.starts_with("virtio") {
            return false;
        }
    }
    saw_card
}

/// The picture asked for with `--shot`: the file, and the seconds to wait
/// before it is taken. See `Message::Shoot`.
static SHOT: std::sync::OnceLock<(std::path::PathBuf, f64)> = std::sync::OnceLock::new();

/// The window's size, when `--size` gave one, and what `--show` asked of
/// the day paper, the month paper and the temperature drum, in that order:
/// open, a tile, or nothing said.
static SIZE: std::sync::OnceLock<iced::Size> = std::sync::OnceLock::new();
static SHOW: std::sync::OnceLock<[Option<bool>; 3]> = std::sync::OnceLock::new();

/// The size the window opens at.
fn first_size() -> iced::Size {
    SIZE.get().copied().unwrap_or(iced::Size::new(760.0, 900.0))
}

/// `760x900` as a size; None for anything that is not two numbers, or is
/// too small to be a window.
fn parse_size(text: &str) -> Option<iced::Size> {
    let (w, h) = text.split_once(['x', 'X'])?;
    let (w, h): (f32, f32) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    (w >= 100.0 && h >= 100.0 && w <= 16384.0 && h <= 16384.0).then(|| iced::Size::new(w, h))
}

fn logs_dir() -> std::path::PathBuf {
    LOGS.get().cloned().unwrap_or_else(log::state_dir)
}

fn main() -> iced::Result {
    let mut renderer: Option<String> = None;
    let mut shot: Option<std::path::PathBuf> = None;
    let mut shot_after = SHOT_AFTER;
    let mut start = Scale::new(ScaleMode::Hold, Mapping::Linear, Ink::Loudest);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--logs" => {
                if let Some(d) = args.next() {
                    let _ = LOGS.set(std::path::PathBuf::from(d));
                }
            }
            "--theme" => {
                if let Some(t) = args.next() {
                    let _ = SKIN.set(Skin::named(&t));
                }
            }
            "--renderer" => {
                renderer = args.next();
            }
            "--size" => {
                if let Some(size) = args.next().as_deref().and_then(parse_size) {
                    let _ = SIZE.set(size);
                }
            }
            "--show" => {
                if let Some(what) = args.next() {
                    let _ = SHOW.set([
                        show_asked(&what, "days"),
                        show_asked(&what, "months"),
                        show_asked(&what, "temp"),
                    ]);
                }
            }
            "--shot" => {
                shot = args.next().map(std::path::PathBuf::from);
            }
            // HOW THE WINDOW STARTS, AS THE KEYS WOULD LEAVE IT. A picture
            // taken with `--shot` cannot be given a key, and somebody who
            // always wants the robust top should not have to press `s` twice
            // every morning.
            "--scale" => {
                if let Some(m) = args.next().as_deref().and_then(ScaleMode::parse) {
                    start.mode = m;
                }
            }
            "--symlog" => start.mapping = Mapping::Symlog,
            "--ink" => match args.next().as_deref() {
                Some("capped") => start.ink = Ink::Capped,
                Some("loudest") => start.ink = Ink::Loudest,
                _ => {}
            },
            "--shot-after" => {
                if let Some(s) = args.next().and_then(|s| s.parse::<f64>().ok()) {
                    shot_after = s.clamp(0.0, 86400.0);
                }
            }
            "-h" | "--help" => {
                println!("radbeeper-gui -- a window onto the counters");
                println!();
                println!("  --logs DIR    where the serving radbeeper keeps its socket");
                println!("  --theme T     dark, antiquity, or auto (the default:");
                println!("                whatever ~/.config/copal/current says)");
                println!("  --renderer R  wgpu or tiny-skia (the default: wgpu,");
                println!("                except on a virtio GPU, which has none)");
                println!("  --size WxH    the size the window opens at (760x900)");
                println!("  --show LIST   how the window starts: any of days, months and");
                println!("                temp, with commas between; a name alone is that");
                println!("                paper open, and NAME:tile is it tucked into the");
                println!("                dial band (days,months:tile,temp)");
                println!("  --scale MODE  the counts' scale: hold (the default), robust,");
                println!("                bands, fit or lock");
                println!("  --symlog      the counts' bars on a symlog height, not linear");
                println!("  --ink HOW     the drum's ink: loudest (the default) or capped");
                println!("  --shot FILE   save the window's own picture as a PNG, and exit");
                println!("  --shot-after SECONDS");
                println!("                how long to wait before taking it (20)");
                println!();
                println!("Keys: q closes the window; d, m and t open the day paper, the");
                println!("month paper and the temperature drum, and tuck them back into");
                println!("the dial band. A click on a tile, a paper or a thermometer");
                println!("does the same. s turns the counts' scale through hold, robust,");
                println!("bands, fit and lock; l turns their bars between linear and");
                println!("symlog; i turns the drum's ink between the loudest and capped.");
                println!();
                println!("It opens no serial port. Start `radbeeper service` first, or");
                println!("`radbeeper watch`, and this attaches to whichever is serving.");
                return Ok(());
            }
            _ => {}
        }
    }
    let _ = SKIN.set(Skin::detect());
    let _ = START_SCALE.set(start);
    if let Some(file) = shot {
        let _ = SHOT.set((file, shot_after));
    }
    // BEFORE THE RUNTIME STARTS, because it is the runtime's first act that
    // prints. See `pick_renderer`.
    pick_renderer(renderer.as_deref());
    iced::application(App::new, App::update, App::view)
        .title(App::title)
        .subscription(App::subscription)
        .theme(App::theme)
        // AN APPLICATION ID, so a compositor can say anything at all about
        // this window. Without one Hyprland reports its class as the empty
        // string, and a `windowrule` has nothing to match on -- no float, no
        // size, no workspace, no way to pick it out of a tiling layout. The
        // convention is the basename of the .desktop file.
        .window(iced::window::Settings {
            size: first_size(),
            // A PICTURE IS TAKEN WITHOUT SHOWING THE WINDOW. A window that
            // opens is given the keyboard, and `--shot` is run while
            // somebody is working at the same desk; the renderer draws a
            // window that is not shown as it draws one that is.
            visible: SHOT.get().is_none(),
            platform_specific: platform_window(),
            ..Default::default()
        })
        .run()
}

/// The second thing the empty window says: how the counter gets read here.
#[cfg(target_os = "linux")]
const NO_COUNTER_HELP: &str =
    "plug the counter in and switch it on \u{b7} then: doas rc-service radbeeper start, or radbeeper service";
#[cfg(target_os = "macos")]
const NO_COUNTER_HELP: &str =
    "plug the counter in with its own USB cable and switch it on \u{b7} RadBeeper starts reading it within half a minute";
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const NO_COUNTER_HELP: &str = "plug the counter in and switch it on \u{b7} then run: radbeeper service";

/// The part of the window's settings that is the platform's own.
///
/// Linux has the application id; a Mac's window has no such field, and the
/// window is built there so the counter can be read on one.
#[cfg(target_os = "linux")]
fn platform_window() -> iced::window::settings::PlatformSpecific {
    iced::window::settings::PlatformSpecific {
        application_id: "radbeeper-gui".to_string(),
        ..Default::default()
    }
}

#[cfg(not(target_os = "linux"))]
fn platform_window() -> iced::window::settings::PlatformSpecific {
    Default::default()
}

// ------------------------------------------------------------------- scale ---

/// How the cascade's top is chosen: `s` turns through these, and the strip
/// says which it is in, in its own top-left corner.
///
/// THE STRIP HAD ONE ANSWER, AND IT WAS RIGHT FOR A ROOM. The held top --
/// up at once, down over half a minute -- stopped the strip breathing, and
/// at background it is still the best of these. But one row a counter
/// should not have written undid it: on 18 November one tube logged 306
/// counts a second for one half minute between rows of under one, and a
/// held top that has risen to a spike like that draws everything else as a
/// line of pixels along the floor for the minutes it takes to sink back --
/// minutes in which the strip says nothing at all about the room. A scale
/// that answers every question the same way answers that one badly.
///
/// SO THERE ARE FIVE, AND NONE OF THEM MOVES BY ITSELF. Which one is drawn
/// is somebody's choice, made with a key and printed on the strip; the
/// strip never swaps one for another because of what it is showing. That
/// is the rule the dial's fixed scale was made under (see DIAL_FLOOR), and
/// it holds here: a chart whose way of drawing changes when its data does
/// has to be read twice.
///
/// - HOLD, the default and the old behaviour: the top is the tallest bar,
///   up at once, sinking with PEAK_TAU -- now in proportion, so a fall from
///   a thousand to ten takes as long as one from ten to a tenth.
/// - ROBUST: the top leaves out up to four bars that stand far over the
///   rest, with room over what is left, held the same way: see
///   ROBUST_LEFT_OUT and ROBUST_FAR. A bar that is taller is drawn to the top
///   with a caret on it and its value said over it, so a spike is SEEN and
///   does not take the strip with it.
/// - BANDS: the robust top, rounded up to the next of the dial's marks --
///   30, 300, 3000 CPM, and the decades past them -- so the strip's top and
///   the dial's ticks are the same numbers.
/// - FIT: the tallest bar now, held not at all. For a quick look at what
///   the strip holds this second, knowing it will jump.
/// - LOCK: the top as it was when the key was pressed, until it is pressed
///   again. For holding two stretches to one scale while they pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScaleMode {
    Hold,
    Robust,
    Bands,
    Fit,
    Lock,
}

impl ScaleMode {
    /// The one after this, round to the first again.
    fn next(self) -> ScaleMode {
        match self {
            ScaleMode::Hold => ScaleMode::Robust,
            ScaleMode::Robust => ScaleMode::Bands,
            ScaleMode::Bands => ScaleMode::Fit,
            ScaleMode::Fit => ScaleMode::Lock,
            ScaleMode::Lock => ScaleMode::Hold,
        }
    }

    fn name(self) -> &'static str {
        match self {
            ScaleMode::Hold => "hold",
            ScaleMode::Robust => "robust",
            ScaleMode::Bands => "bands",
            ScaleMode::Fit => "fit",
            ScaleMode::Lock => "lock",
        }
    }

    /// The mode a word names, for `--scale`.
    fn parse(word: &str) -> Option<ScaleMode> {
        let mut m = ScaleMode::Hold;
        for _ in 0..5 {
            if m.name() == word.trim().to_ascii_lowercase() {
                return Some(m);
            }
            m = m.next();
        }
        None
    }
}

/// How a bar's value becomes its height: `l` turns between the two.
///
/// LINEAR IS THE TRUTH ABOUT PROPORTION and the default: a bar twice as
/// tall counted twice as much. SYMLOG is the truth about a strip that has
/// to hold a quiet second and a spike at once. A plain logarithm cannot --
/// it has nowhere to put a second that counted nothing, and at background
/// most of the finest tier's seconds count nothing or one. So the mapping
/// is asinh(v / knee): straight through nought, as linear as linear up to
/// the knee, and logarithmic above it. The knee is the room's own rate
/// (see `knee_of`), so background sits on the bend and every decade over
/// it has the same height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mapping {
    Linear,
    Symlog,
}

impl Mapping {
    fn name(self) -> &'static str {
        match self {
            Mapping::Linear => "lin",
            Mapping::Symlog => "symlog",
        }
    }
}

/// How the drum's ink is scaled: `i` turns between the two. See
/// `drum::capped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ink {
    /// To the loudest thing on the paper, as it always was.
    Loudest,
    /// To a fixed multiple of the luck line, saturating over it.
    Capped,
}

/// The lowest the strip's top goes: one count a second.
///
/// UNDER IT THE STRIP WOULD DRAW FRACTIONS OF A COUNT as if they were
/// something. The finest tier is whole counts in whole seconds, so a strip
/// whose tallest bar is under one has nothing in its finest tier at all,
/// and scaling the coarse tiers' means up to fill the height would draw
/// the luck of a quiet minute as a landscape. It is what the cascade's
/// `peak.max(1.0)` always was.
const SCALE_FLOOR: f64 = 1.0;

/// How many of the tallest bars the robust top leaves out, and the room
/// left over the one it is taken from.
///
/// FOUR BARS, COUNTED, AND NOT A SHARE OF THEM. A burst of a few seconds
/// -- the one it was made for, on 18 November, was three -- is four bars
/// at most wherever it has got to on the strip, since every tier holds a
/// stretch of time once; a source carried past the tube for longer fills
/// five or more, and sets the top. It was a percentile for an afternoon,
/// the 99.5th and then the 98th, and both were the wrong question twice
/// over: the first burst it was shown fell across two of the counter's
/// beats, so leaving out the tallest bar left the second to set the top;
/// and a strip three minutes old has sixty bars filled and not 240, so a
/// fiftieth of it was one bar again.
///
/// A strip with too few bars to leave four out of and still have a
/// question -- the first seconds after the window opens -- is drawn to its
/// tallest, as the hold would draw it.
///
/// AND ONLY BARS FAR OVER THE REST. Out of the four, a bar is left out only
/// if it stands more than ROBUST_FAR times the fifth tallest; the tallest
/// that does not is the one the top is taken from. Leaving out the four
/// tallest whatever they were clipped the room itself: at twenty counts a
/// minute most one-second bars are nought or one, the fifth tallest is one,
/// and every second that counted two or three -- luck, and a dozen of them
/// on a strip -- came out with a caret on it and "over" beside the burst,
/// as if the room had four bursts in it. A burst is a hundred times the
/// rest, not twice.
///
/// The headroom is so the tallest bar that is not a burst stands a little
/// under the top rather than touching it, which would read as clipped.
const ROBUST_LEFT_OUT: usize = 4;
const ROBUST_FAR: f64 = 4.0;
const ROBUST_HEADROOM: f64 = 1.25;

/// How far over where it is going a held top may be and still be called
/// settled. Five per cent is less than a pixel's worth on most strips.
const SETTLED: f64 = 1.05;

/// The tallest of `values`, and never under SCALE_FLOOR.
fn tallest(values: &[f64]) -> f64 {
    values.iter().copied().fold(SCALE_FLOOR, f64::max)
}

/// The robust top of `values`: the tallest bar not far over the fifth
/// tallest, with room over it. See ROBUST_LEFT_OUT and ROBUST_FAR.
fn robust_top(values: &[f64]) -> f64 {
    if values.len() <= ROBUST_LEFT_OUT * 4 {
        return tallest(values);
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| b.total_cmp(a));
    let fifth = v[ROBUST_LEFT_OUT];
    let kept = v[..=ROBUST_LEFT_OUT]
        .iter()
        .copied()
        .find(|x| *x <= fifth * ROBUST_FAR)
        .unwrap_or(fifth);
    (kept * ROBUST_HEADROOM).max(SCALE_FLOOR)
}

/// The smallest of the dial's marks at or over a rate of `per_second`, as
/// a rate a second: 30, 300 and 3000 CPM, and on past the dial in decades.
///
/// THE DIAL'S MARKS AND NOT ROUND NUMBERS OF ITS OWN, because the strip
/// and the dial sit one over the other and are about one room: a top at
/// 300 is a bar as tall as the strip reading what the dial's two-thirds
/// tick reads. Past 3000 the dial pegs; the strip goes on by tens, since a
/// bar has to stand somewhere.
fn band_top(per_second: f64) -> f64 {
    let cpm = per_second.max(0.0) * 60.0;
    let mut mark = DIAL_FLOOR * 10.0;
    while mark < cpm {
        mark *= 10.0;
    }
    mark / 60.0
}

/// A held level, `held`, moved toward `target` over `dt` seconds: up at
/// once, and down IN PROPORTION, with a time constant of `tau`.
///
/// IN PROPORTION AND NOT IN COUNTS. The old hold closed the same fraction
/// of the DIFFERENCE each second, so after a spike of a thousand the top
/// spent its first half minute coming down through hundreds -- falling
/// fast where nothing was to be seen, and arriving at the room's own level
/// on the same curve as everything else. Moving the LOGARITHM closes the
/// same fraction of the RATIO instead, so every decade of the fall takes
/// the same time, and the last decade -- the one the room is in -- is no
/// slower than the first.
fn sink(held: f64, target: f64, dt: f64, tau: f64) -> f64 {
    if !(held > 0.0) || !(target > 0.0) || target >= held {
        return target;
    }
    let k = 1.0 - (-dt.max(0.0) / tau).exp();
    (held.ln() + (target.ln() - held.ln()) * k).exp()
}

/// The cascade's scale: the mode it is in, how a value becomes a height,
/// how the drum's ink is scaled, and the top it has come to.
#[derive(Debug, Clone, Copy)]
struct Scale {
    mode: ScaleMode,
    mapping: Mapping,
    ink: Ink,
    /// The level the hold sinks from: the tallest bar for HOLD, the robust
    /// top for ROBUST and BANDS.
    held: f64,
    /// What the strip is drawn to.
    top: f64,
    /// What the top would be with no hold at all: where a settling scale is
    /// going, and what tells it that it is.
    target: f64,
}

impl Scale {
    fn new(mode: ScaleMode, mapping: Mapping, ink: Ink) -> Scale {
        Scale { mode, mapping, ink, held: 0.0, top: SCALE_FLOOR, target: SCALE_FLOOR }
    }

    /// Another second of the strip: `values` are every bar on it, and `dt`
    /// the seconds since the last.
    fn step(&mut self, values: &[f64], dt: f64) {
        match self.mode {
            ScaleMode::Hold => {
                self.target = tallest(values);
                self.held = sink(self.held, self.target, dt, PEAK_TAU);
                self.top = self.held;
            }
            ScaleMode::Robust => {
                self.target = robust_top(values);
                self.held = sink(self.held, self.target, dt, PEAK_TAU);
                self.top = self.held;
            }
            // HELD BEFORE IT IS ROUNDED, so the band does not flap. A robust
            // top sitting on a mark would put the strip a decade up and
            // down every other second; held, it steps up at once and comes
            // down only once the hold has sunk under the mark below.
            ScaleMode::Bands => {
                let robust = robust_top(values);
                self.held = sink(self.held, robust, dt, PEAK_TAU);
                self.target = band_top(robust);
                self.top = band_top(self.held);
            }
            ScaleMode::Fit => {
                self.target = tallest(values);
                self.held = self.target;
                self.top = self.target;
            }
            ScaleMode::Lock => {}
        }
    }

    /// The next mode. THE NEW ONE BEGINS FROM THE TOP AS DRAWN, so the
    /// strip does not jump on the keypress: it moves from there by its new
    /// rule as the seconds come, and LOCK holds exactly what was on the
    /// glass when the key went down.
    fn turn(&mut self) {
        self.mode = self.mode.next();
        self.held = self.top;
        self.target = self.top;
    }

    /// Whether the top is still on its way down to where it is going, which
    /// the strip says, so a sinking scale is not read as a falling rate.
    fn settling(&self) -> bool {
        matches!(self.mode, ScaleMode::Hold | ScaleMode::Robust | ScaleMode::Bands)
            && self.top > self.target * SETTLED
    }
}

/// Whether a bar of `value` is over the top of a strip drawn to `top`, and
/// so drawn to the top with a caret on it.
fn clipped(value: f64, top: f64) -> bool {
    value > top * (1.0 + 1e-9)
}

/// The room's own rate, a second a tube: the longest average that has an
/// answer, which is where the symlog bends. Never under one count a minute.
///
/// THE LONGEST, because the knee is the level the strip is drawn AROUND,
/// and a knee that moved with the last half minute would be the moving
/// scale this is not supposed to have.
fn knee_of(averages: &[(f64, Option<f64>, Option<f64>)]) -> f64 {
    averages
        .iter()
        .rev()
        .find_map(|(_, mean, _)| *mean)
        .map_or(1.0, |cpm| cpm.max(1.0))
        / 60.0
}

/// How far up a strip drawn to `top` a bar of `value` stands, from nought
/// to one, and held there at the ends.
fn lift(value: f64, top: f64, mapping: Mapping, knee: f64) -> f64 {
    if !(value > 0.0) || !(top > 0.0) {
        return 0.0;
    }
    let f = match mapping {
        Mapping::Linear => value / top,
        Mapping::Symlog => {
            let k = knee.max(1e-9);
            (value / k).asinh() / (top / k).asinh()
        }
    };
    f.clamp(0.0, 1.0)
}

/// The value a strip drawn to `top` has at `fraction` of its height: the
/// inverse of `lift`, which the tests hold it to.
#[cfg(test)]
fn unlift(fraction: f64, top: f64, mapping: Mapping, knee: f64) -> f64 {
    let f = fraction.clamp(0.0, 1.0);
    match mapping {
        Mapping::Linear => f * top,
        Mapping::Symlog => {
            let k = knee.max(1e-9);
            k * (f * (top / k).asinh()).sinh()
        }
    }
}

/// Where the ticks up the strip are, as rates a second, lowest first.
///
/// LINEAR: even steps of one, two or five times a power of ten, in CPM,
/// three to five of them under the top. SYMLOG: the dial's marks -- 3, 30,
/// 300 CPM and on -- because those are the decades the mapping spaces
/// evenly, and the numbers the dial is already read in. Either way a tick
/// too close to the one under it for its words to fit is left out.
fn strip_ticks(top: f64, mapping: Mapping, knee: f64) -> Vec<f64> {
    let top_cpm = top * 60.0;
    let mut out: Vec<f64> = Vec::new();
    match mapping {
        Mapping::Linear => {
            let rough = top_cpm / 4.0;
            let power = 10f64.powf(rough.max(1e-9).log10().floor());
            let step = [1.0, 2.0, 5.0, 10.0]
                .iter()
                .map(|m| m * power)
                .find(|s| top_cpm / s <= 5.0)
                .unwrap_or(10.0 * power);
            let mut v = step;
            while v <= top_cpm * (1.0 + 1e-9) {
                out.push(v / 60.0);
                v += step;
            }
        }
        Mapping::Symlog => {
            let mut mark = DIAL_FLOOR;
            while mark <= top_cpm * (1.0 + 1e-9) {
                out.push(mark / 60.0);
                mark *= 10.0;
            }
        }
    }
    let mut kept: Vec<f64> = Vec::new();
    for v in out {
        let f = lift(v, top, mapping, knee);
        if kept.last().is_none_or(|w| f - lift(*w, top, mapping, knee) >= 0.12) && f >= 0.06 {
            kept.push(v);
        }
    }
    kept
}

/// How tall a tick's words are, in the layer over the counts.
const TICK_WORDS_H: f32 = 11.0;

/// The two portions of the counts' share that put a tick's words across
/// its line, for a tick `fraction` of the way up, in a share `region`
/// pixels high, with words `label` pixels high.
///
/// THE SHARE IS NOT THE STRIP. The layer the words are in begins under
/// the captions, which cover the top of the strip less its band of log
/// ticks, and ends two pixels under its floor, where the canvas leaves a
/// margin: so the strip is eight pixels taller than the share, and a tick
/// placed by its fraction of the share stood up to fifteen pixels off its
/// line at the top. Solved for where the words' middle should be, from
/// the share's own height -- an estimate, but an error in it moves a
/// tick's words by that error times how far the fraction is from right,
/// which is a pixel or two. A tick under the captions has its words at the
/// head of the share, which is as near as they can be.
fn tick_portions(fraction: f64, region: f32, label: f32) -> (u16, u16) {
    let (over, under) = ((ROW_H - 3.0) as f64, 2.0f64);
    let (r, l, f) = (region.max(label + 1.0) as f64, label as f64, fraction.clamp(0.0, 1.0));
    let middle = r - under - f * (r + over - under);
    let w = ((middle - l / 2.0) / (r - l)).clamp(0.0, 1.0);
    (((w * 1000.0).round() as u16).max(1), (((1.0 - w) * 1000.0).round() as u16).max(1))
}

/// A rate a second as the CPM it is: whole counts a minute, and a tenth
/// under ten where the tenth is there.
///
/// NO "k". A spike over the top is said in full -- 18401, not 18k --
/// because the number it is said in is the one somebody looks for in the
/// log afterwards, and the report gives it to the count.
fn cpm_words(per_second: f64) -> String {
    let cpm = per_second * 60.0;
    if cpm >= 10.0 || cpm == cpm.round() {
        format!("{:.0}", cpm)
    } else {
        format!("{:.1}", cpm)
    }
}

/// What `--scale`, `--symlog` and `--ink` asked the window to start in.
static START_SCALE: std::sync::OnceLock<Scale> = std::sync::OnceLock::new();

// ---------------------------------------------------------------- messages ---

/// A held range that snaps outward and drifts back like molasses.
///
/// A PEAK HOLD THAT FORGETS SLOWLY. The needle bounces around several times a
/// second and the eye cannot integrate that; what a person actually wants off
/// a dial is *where has it been lately*. So each extreme moves out instantly
/// when the reading pushes past it -- the needle shoves the bug -- and creeps
/// back toward the reading with a time constant of the window it stands for.
/// A true windowed min and max would be exact and would also lurch every time
/// an old extreme fell out of the window, which on a dial reads as a fault.
#[derive(Debug, Clone, Copy)]
struct Drift {
    lo: f64,
    hi: f64,
    tau: f64,
    seeded: bool,
}

impl Drift {
    fn new(tau: f64) -> Drift {
        Drift { lo: 0.0, hi: 0.0, tau, seeded: false }
    }

    fn push(&mut self, v: f64, dt: f64) {
        if !self.seeded {
            self.lo = v;
            self.hi = v;
            self.seeded = true;
            return;
        }
        let creep = 1.0 - (-dt / self.tau).exp();
        self.hi = if v > self.hi { v } else { self.hi + (v - self.hi) * creep };
        self.lo = if v < self.lo { v } else { self.lo + (v - self.lo) * creep };
    }

    fn range(&self) -> Option<(f64, f64)> {
        self.seeded.then_some((self.lo, self.hi))
    }
}

/// A needle with mass, which is the other half of how the bugs move.
///
/// THE BUGS SNAP OUT AND CREEP BACK; THE NEEDLE LEANS BOTH WAYS. They are the
/// same idea -- a reading is not a number, it is a number with a history, and
/// an instrument that jumps between them throws the history away -- but a
/// range mark and a pointer want different asymmetries. A bug must not miss
/// an excursion, so it moves out instantly. A needle must be readable, so it
/// moves out FAST and settles back slower: the quarter second is quick enough
/// that a source passing under the tube is not smoothed away, and the
/// nine-tenths coming back is what stops a lone Poisson lump from reading as
/// a spike.
///
/// This is what every moving-coil meter does mechanically and what every VU
/// meter specifies deliberately. Without it the needle teleports once a
/// second and the eye cannot follow which way it went -- which is the whole
/// reason for drawing a dial rather than printing the number.
#[derive(Debug, Clone, Copy)]
struct Ballistic {
    at: f64,
    rise: f64,
    fall: f64,
    seeded: bool,
}

impl Ballistic {
    fn new(rise: f64, fall: f64) -> Ballistic {
        Ballistic { at: 0.0, rise, fall, seeded: false }
    }

    /// Move `dt` seconds toward `target`, and say where that leaves it.
    fn push(&mut self, target: f64, dt: f64) -> f64 {
        if !self.seeded {
            // A NEEDLE THAT HAS NEVER READ ANYTHING STARTS WHERE IT IS, not
            // at zero. Attaching to a service that has been up since
            // breakfast would otherwise sweep the needle up from the stop
            // over the first second, which looks like an event and is not one.
            self.at = target;
            self.seeded = true;
            return self.at;
        }
        let tau = if target > self.at { self.rise } else { self.fall };
        self.at += (target - self.at) * (1.0 - (-dt / tau.max(1e-3)).exp());
        self.at
    }

    fn at(&self) -> Option<f64> {
        self.seeded.then_some(self.at)
    }
}

/// The arrivals of the last half minute, for the meters that cannot wait.
///
/// WHY NOT `Windows`, WHICH ALREADY DOES THIS. Because `Windows::average`
/// answers None until the window is full and is keyed by the spans the server
/// declared, and because what the meters need is not the same question: this
/// is asked between samples, at whatever moment the needle is being drawn,
/// over a window that ends NOW rather than at the last sample.
///
/// THE DIVISOR IS THE SAMPLES, NOT THE SECONDS. Every sample covers one
/// second of one tube, so `sum * 60 / samples` is counts per minute per tube
/// -- the mean the tubes agree on -- whatever the tube count is and whatever
/// happens to a tube mid-window. Dividing by `span * tubes` instead reports a
/// tube that has stopped answering as the room having gone quiet.
#[derive(Debug, Default)]
struct Recent {
    q: VecDeque<(f64, u32)>,
}

impl Recent {
    fn push(&mut self, when: f64, counts: u32) {
        self.q.push_back((when, counts));
        let cutoff = when - RECENT_KEEP;
        while self.q.front().map(|(t, _)| *t < cutoff).unwrap_or(false) {
            self.q.pop_front();
        }
    }

    /// CPM per tube over the `span` seconds ending at `now`, or None if
    /// nothing was heard in them.
    fn rate(&self, now: f64, span: f64) -> Option<f64> {
        let cutoff = now - span;
        let mut sum = 0u64;
        let mut n = 0u32;
        // EVERY SAMPLE IN THE WINDOW, NOT EVERY SAMPLE UNTIL THE FIRST OLD
        // ONE. Arrival order is not quite time order: the tubes are read on
        // separate threads and a sample stamped 9.95 can be delivered after
        // one stamped 10.00. Scanning backwards and stopping at the first
        // sample outside the window would then throw away everything before
        // the inversion -- which, for a one-second window holding two
        // samples, is the whole reading. The queue is half a minute of
        // arrivals, so looking at all of it costs nothing worth saving.
        for (t, c) in self.q.iter() {
            if *t > cutoff {
                sum += *c as u64;
                n += 1;
            }
        }
        (n > 0).then(|| sum as f64 * 60.0 / n as f64)
    }

    /// The newest sample's time, which is not necessarily the last one
    /// pushed; see `rate`.
    fn newest(&self) -> Option<f64> {
        self.q.iter().map(|(t, _)| *t).fold(None, |best: Option<f64>, t| {
            Some(best.map_or(t, |b| if t > b { t } else { b }))
        })
    }
}

/// The collecting meter, and only it: the numbers that have to move.
///
/// SENT APART FROM THE SNAPSHOT, AND OFTEN. See METER_MS.
#[derive(Debug, Clone, Copy, Default)]
struct Meters {
    /// The newest whole second, as soon as a second of arrivals has gone by
    /// rather than when the next second's first sample turns up.
    live: Option<f64>,
    /// Three seconds, which is what the needle is pointing at.
    live3: Option<f64>,
    /// Half a minute, which is where the slow pointer sits.
    live30: Option<f64>,
    /// Where the needle actually IS, which is not the same thing: see
    /// `Ballistic`.
    needle: Option<f64>,
    /// The half-minute and minute ranges the reading has been bouncing
    /// between, drifting inward.
    range30: Option<(f64, f64)>,
    range60: Option<(f64, f64)>,
}

impl Meters {
    /// Whether this is different enough from what was last sent to be worth a
    /// re-render.
    ///
    /// A PANEL THAT REDRAWS TWELVE TIMES A SECOND FOR NOTHING is a quarter of
    /// a core on the software renderer this usually runs on, and a steady
    /// reading is the ordinary case. So the needle's motion is what buys the
    /// frame: when it has settled, the once-a-second snapshot is the only
    /// thing redrawing the window, exactly as before any of this.
    fn worth_sending(&self, last: &Meters) -> bool {
        let moved = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (Some(x), Some(y)) => (x - y).abs() > 0.05 + 0.002 * y.abs(),
            (x, y) => x.is_some() != y.is_some(),
        };
        moved(self.needle, last.needle)
            || moved(self.live, last.live)
            || moved(self.live30, last.live30)
            || self.range30 != last.range30
            || self.range60 != last.range60
    }
}

/// One spectrum of the overlay, as the interface needs it.
#[derive(Debug, Clone)]
struct Layer {
    window: usize,
    rel: Vec<f64>,
    /// The height a peak has to clear before it means anything, which is
    /// what the luck line across the overlay is drawn at.
    luck: f64,
}

/// Everything the interface knows, computed by the feed thread.
#[derive(Debug, Clone)]
struct Snapshot {
    counters: Vec<CounterId>,
    /// span, the mean CPM across the tubes, and its one-sigma.
    averages: Vec<(f64, Option<f64>, Option<f64>)>,
    /// Each tube on its own, over the headline window.
    per: Vec<Option<f64>>,
    /// What each tube counted in its newest second, as the interleave was
    /// given it: None for a tube that is not answering, which is drawn as
    /// nothing and never as nought.
    latest: Vec<Option<u32>>,
    /// How many tubes are answering, and so how many the room is the mean of.
    live: usize,
    elapsed: f64,
    headline: Option<f64>,
    headline_sigma: Option<f64>,
    now: u32,
    total: u64,
    /// Mean gap between one tube's sample and the next tube's, in seconds.
    /// Half a second is the ideal interleave; see `phase_note`.
    phase: Option<f64>,
    strip: Vec<Tier>,
    /// Which tube each of the newest samples came from, newest last, only as
    /// far back as the finest tier can show. See `Chart::cascade`.
    sources: Vec<u8>,
    samples: i64,
    every: i64,
    layers: Vec<Layer>,
    /// The trail's rows, newest first; how many have ever been taken;
    /// the seconds since the newest, and until the first.
    fall: Arc<Vec<analysis::TrailRow>>,
    fall_made: u64,
    fall_age: usize,
    fall_luck: f32,
    /// Where the strip's seconds end, as the strip counts them, and what to
    /// add to one of its seconds to have the clock's. See
    /// `analysis::bar_spans`.
    strip_end: i64,
    strip_shift: i64,
    /// Which tube drew it, the line, when, and whether its spectrum was
    /// flat at the time. An emission is an audit record of ONE source.
    random: Option<(usize, String, String, bool)>,
    pool: String,
    /// Each counter's newest temperature, in degrees Celsius; None for a
    /// counter that has given none, which has no thermometer drawn.
    temps: Vec<Option<f64>>,
    /// Each one's temperature drum, and how many times they have been
    /// made, so the canvas knows when to draw one again.
    drums: Arc<Vec<Option<TempDrum>>>,
    drums_made: u64,
    /// The day paper's lines and the month paper's, newest first, None an
    /// empty track; and how many times they have been read.
    days: Arc<Vec<Option<LongRow>>>,
    months: Arc<Vec<Option<LongRow>>>,
    long_made: u64,
}

impl Snapshot {
    fn tubes(&self) -> usize {
        self.counters.len().max(1)
    }
}

#[derive(Debug, Clone)]
enum Message {
    Update(Box<Snapshot>),
    /// The collecting meter, on its own beat. See METER_MS.
    Moved(Meters),
    Adrift(String),
    /// The window changed size. See `App::view`: what gets dropped first.
    Resized(iced::Size),
    /// Where the pointer is on the chart, or that it has left it.
    Hover(Option<iced::Point>),
    /// `q` was pressed. See `App::subscription`.
    Quit,
    /// A thermometer was clicked, or `t` pressed with none named: open the
    /// temperature drum, turn it to another counter, or shut it. See
    /// `next_open`.
    Temp(Option<usize>),
    /// A tile or a paper was clicked, or `d` or `m` pressed: open what is
    /// a tile, tuck away what is open.
    Fold(Fold),
    /// `s`: the cascade's next scale mode. See `ScaleMode`.
    TurnScale,
    /// `l`: the cascade's bars from linear to symlog and back. See `Mapping`.
    TurnMapping,
    /// `i`: the drum's ink to the loudest, or capped. See `Ink`.
    TurnInk,
    /// `--shot`: the wait is over, and then the picture the renderer made.
    Shoot,
    Shot(iced::window::Screenshot),
}

// ------------------------------------------------------------------- state ---

struct App {
    skin: Skin,
    shot: Option<Snapshot>,
    /// The collecting meter, which arrives between snapshots and more often
    /// than them.
    meters: Meters,
    adrift: String,
    cpm_per_usvh: f64,
    /// What the compositor has actually given us, which on a tiling desktop
    /// is whatever is left after every other window has had its share.
    size: iced::Size,
    /// Where the pointer is on the chart. See `Chart::update`.
    hover: Option<iced::Point>,
    /// Whose temperature drum is open, if one is; and whether `--show temp`
    /// is still waiting for the first temperature to open one.
    temp_open: Option<usize>,
    temp_wanted: bool,
    /// Whether the day paper and the month paper are open, where somebody
    /// has said; None is the default, which `fold_open` has.
    days_open: Option<bool>,
    months_open: Option<bool>,
    /// The cascade's scale, and when it last took a step. See `Scale`.
    strip_scale: Scale,
    stepped: Option<Instant>,
}

impl App {
    fn new() -> (App, iced::Task<Message>) {
        (
            App {
                skin: SKIN.get().cloned().unwrap_or_else(Skin::dark),
                shot: None,
                meters: Meters::default(),
                adrift: "looking for the counters...".into(),
                cpm_per_usvh: 153.8,
                size: first_size(),
                hover: None,
                temp_open: None,
                temp_wanted: SHOW.get().is_some_and(|s| s[2] == Some(true)),
                days_open: SHOW.get().and_then(|s| s[0]),
                months_open: SHOW.get().and_then(|s| s[1]),
                strip_scale: START_SCALE
                    .get()
                    .copied()
                    .unwrap_or(Scale::new(ScaleMode::Hold, Mapping::Linear, Ink::Loudest)),
                stepped: None,
            },
            iced::Task::none(),
        )
    }

    fn title(&self) -> String {
        match self.shot.as_ref().and_then(|s| s.headline) {
            Some(cpm) => format!("{:.0} CPM -- radbeeper", cpm),
            None => "radbeeper".into(),
        }
    }

    fn update(&mut self, message: Message) -> iced::Task<Message> {
        match message {
            Message::Update(s) => {
                if self.temp_wanted {
                    if let Some(k) = s.temps.iter().position(Option::is_some) {
                        self.temp_open = Some(k);
                        self.temp_wanted = false;
                    }
                }
                // THE SCALE TAKES ITS STEP HERE, where the key that chooses
                // it lands, and not in the feed, which cannot know which top
                // is wanted. By the clock and not by the count of snapshots,
                // so a hold sinks over half a minute however often they come.
                let now = Instant::now();
                let dt = self
                    .stepped
                    .map_or(1.0, |t| now.duration_since(t).as_secs_f64())
                    .clamp(0.0, 5.0);
                self.stepped = Some(now);
                let values: Vec<f64> =
                    s.strip.iter().flat_map(|t| t.values.iter().flatten()).copied().collect();
                self.strip_scale.step(&values, dt);
                self.shot = Some(*s);
            }
            Message::TurnScale => self.strip_scale.turn(),
            Message::TurnMapping => {
                self.strip_scale.mapping = match self.strip_scale.mapping {
                    Mapping::Linear => Mapping::Symlog,
                    Mapping::Symlog => Mapping::Linear,
                }
            }
            Message::TurnInk => {
                self.strip_scale.ink = match self.strip_scale.ink {
                    Ink::Loudest => Ink::Capped,
                    Ink::Capped => Ink::Loudest,
                }
            }
            Message::Fold(what) => {
                let have = |rows: fn(&Snapshot) -> &Arc<Vec<Option<LongRow>>>| {
                    self.shot.as_ref().map_or(0, |s| long_have(rows(s)))
                };
                match what {
                    Fold::Days => {
                        let open = fold_open(what, self.days_open, have(|s| &s.days));
                        self.days_open = Some(!open);
                    }
                    Fold::Months => {
                        let open = fold_open(what, self.months_open, have(|s| &s.months));
                        self.months_open = Some(!open);
                    }
                    // The temperature's is whose drum is open: see below.
                    Fold::Temp => return self.update(Message::Temp(None)),
                }
            }
            Message::Temp(asked) => {
                let have: Vec<usize> = self
                    .shot
                    .iter()
                    .flat_map(|s| s.temps.iter().enumerate())
                    .filter_map(|(k, t)| t.map(|_| k))
                    .collect();
                self.temp_open = next_open(self.temp_open, asked, &have);
            }
            Message::Moved(m) => self.meters = m,
            Message::Adrift(why) => {
                self.shot = None;
                self.meters = Meters::default();
                self.adrift = why;
            }
            Message::Resized(size) => self.size = size,
            Message::Hover(at) => self.hover = at,
            // THE SAME AS CLOSING THE WINDOW, and as cheap: see the top of
            // the file. Nothing is being written that an exit could cut
            // short, so there is nothing to flush first.
            Message::Quit => return iced::exit(),
            // THE WINDOW'S OWN PICTURE, asked of the renderer that drew it:
            // what is saved is what was on the glass, whatever is in front
            // of the window and whether or not anything can see the screen.
            Message::Shoot => {
                return iced::window::latest()
                    .and_then(iced::window::screenshot)
                    .map(Message::Shot);
            }
            Message::Shot(picture) => {
                if let Some((file, _)) = SHOT.get() {
                    let png = png_of(picture.size.width, picture.size.height, &picture.rgba);
                    match std::fs::write(file, png) {
                        Ok(()) => println!(
                            "{} {}x{}",
                            file.display(), picture.size.width, picture.size.height
                        ),
                        Err(why) => eprintln!("radbeeper-gui: {}: {}", file.display(), why),
                    }
                }
                return iced::exit();
            }
        }
        iced::Task::none()
    }

    /// A NAMED FUNCTION, NOT A CLOSURE. `|_| Theme::CatppuccinMocha` looks
    /// like the obvious spelling and does not compile: the builder wants a
    /// function that works for any lifetime of the borrow, and inference will
    /// not generalise a closure that far.
    fn theme(&self) -> Theme {
        self.skin.theme()
    }

    fn subscription(&self) -> Subscription<Message> {
        // ONE SOURCE OF DATA, AND NO TIMER BESIDE IT. A snapshot lands every
        // second while anything is attached, which is the same beat a clock
        // tick would have had -- and `iced::time::every` needs a tokio or
        // smol backend this crate deliberately does not carry. The other
        // subscription is not data; it is how much room there is to put it in.
        // The third is the keyboard, for one key: a plain `q` closes the
        // window, as it does in every pager and viewer this sits beside.
        // Plain means without Ctrl, Alt or Super, so that a compositor
        // binding with `q` in it -- Hyprland's own close-window chord is
        // Super+q -- is left to the compositor and not answered twice.
        // And with `--shot`, a fourth: one message when the wait is over.
        let shoot = if SHOT.get().is_some() {
            Subscription::run(shoot_when_due)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            shoot,
            Subscription::run(feed),
            iced::window::resize_events().map(|(_, size)| Message::Resized(size)),
            // AND THREE MORE, PLAIN IN THE SAME WAY: `d` and `m` for the day
            // paper and the month paper, and `t` for the temperature drum,
            // which a click on a tile, a paper or a thermometer also opens
            // and tucks away. And three for how things are drawn: `s` turns
            // the cascade's scale mode, `l` its bars between linear and
            // symlog, and `i` the drum's ink between the loudest and capped.
            // These three are the window's own; `watch` in a terminal does
            // not have them.
            //
            // NOT WHILE A PICTURE IS BEING TAKEN. A new window is given the
            // keyboard, and whatever was being typed at the desk when
            // `--shot` opened one arrived here: a `t` shut the drum the
            // picture was to be of, and a `q` would have ended it with no
            // picture at all.
            iced::keyboard::listen().filter_map(|event| match event {
                iced::keyboard::Event::KeyPressed { key, modifiers, .. }
                    if SHOT.get().is_none()
                        && !(modifiers.control() || modifiers.alt() || modifiers.logo()) =>
                {
                    match key.as_ref() {
                        iced::keyboard::Key::Character("q") => Some(Message::Quit),
                        iced::keyboard::Key::Character("t") => Some(Message::Temp(None)),
                        iced::keyboard::Key::Character("d") => Some(Message::Fold(Fold::Days)),
                        iced::keyboard::Key::Character("m") => Some(Message::Fold(Fold::Months)),
                        iced::keyboard::Key::Character("s") => Some(Message::TurnScale),
                        iced::keyboard::Key::Character("l") => Some(Message::TurnMapping),
                        iced::keyboard::Key::Character("i") => Some(Message::TurnInk),
                        _ => None,
                    }
                }
                _ => None,
            }),
        ])
    }

    fn view(&self) -> Element<'_, Message> {
        let Some(s) = self.shot.as_ref() else {
            return container(
                column![
                    text("no counter").size(30).color(self.skin.dim),
                    text(self.adrift.clone()).size(13).color(self.skin.dim),
                    // WHAT TO DO ABOUT IT, because "nothing is serving a
                    // socket" is a fact about the program and the person
                    // has a counter in their hand. The window never opens
                    // the port; something has to be reading the counter for
                    // it to draw, and what starts that differs by machine.
                    text(NO_COUNTER_HELP).size(13).color(self.skin.dim),
                    text("this window picks the counter up by itself when something is reading it")
                        .size(13)
                        .color(self.skin.dim),
                ]
                .spacing(6)
                .align_x(iced::Center),
            )
            .center(Fill)
            .into();
        };

        let tubes = s.tubes();
        // The counters that have given a temperature: a thermometer each,
        // and for one that has given none, nothing, and no room kept.
        let thermos: Vec<(usize, f64)> =
            s.temps.iter().enumerate().filter_map(|(k, t)| t.map(|c| (k, c))).collect();
        // How big the instruments are in this window. Everything about the
        // cluster is measured from it, on the canvas and in the widgets
        // alike, so the two cannot drift apart.
        let scale = dial_scale(self.size, tubes, thermos.len());
        let dial_w = DIAL_W * scale;
        let band_h = cluster_h(tubes, scale);
        // The temperature drum that is open, and the height it has.
        let open: Option<(usize, &TempDrum)> = self
            .temp_open
            .and_then(|k| Some((k, s.drums.get(k)?.as_ref()?)));
        let temp_h = if open.is_some() { temp_room(self.size.height, band_h) } else { 0.0 };
        // Whether there is room for the trail under the spectrum, in what
        // the temperature drum has left.
        let falls = self.size.height - temp_h >= FALL_ROOM;
        // THE LONG PAPERS: how many lines each has to show, which are open,
        // and how many lines the open ones are given of the ground. A
        // window too short for the trail has no ground to put them on.
        let panel_w = (self.size.width - 22.0).max(80.0);
        let (days_have, months_have) = (long_have(&s.days), long_have(&s.months));
        let days_open = falls && fold_open(Fold::Days, self.days_open, days_have);
        let months_open = falls && fold_open(Fold::Months, self.months_open, months_have);
        let ground_px =
            (chart_room(self.size.height, band_h) - temp_h) * ground_parts(falls) as f32 / 100.0;
        let (day_lines, month_lines) = long_lines(
            ground_px,
            s.fall.len(),
            if days_open { days_have } else { 0 },
            if months_open { months_have } else { 0 },
        );
        // WHAT IS NOT OPEN IS A TILE IN THE DIAL BAND, where the band has
        // the room: see `tile_slots`.
        let mut tucked: Vec<Fold> = Vec::new();
        if days_have > 0 && day_lines == 0 {
            tucked.push(Fold::Days);
        }
        if months_have > 0 && month_lines == 0 {
            tucked.push(Fold::Months);
        }
        if open.is_none() && !thermos.is_empty() {
            tucked.push(Fold::Temp);
        }
        let grid = if tubes > 1 { tubes.div_ceil(5) as f32 * 12.0 } else { 0.0 };
        let tiles: Vec<(Fold, Rectangle)> = tucked
            .iter()
            .copied()
            .zip(tile_slots(panel_w, 2.0 * dial_w, band_h, grid, tucked.len()))
            .collect();
        let tint = s.headline.map(|c| self.skin.colour(band(c))).unwrap_or(self.skin.dim);

        // ---- who is on the other end ------------------------------------
        //
        // ONE LINE WHATEVER THE COUNT. Nine counters listed one per line is
        // nine lines of a panel that is trying to be dense; the per-tube
        // readings below already carry the letters and the colours, so this
        // only has to say what they are and where.
        let firmwares: std::collections::BTreeSet<&str> =
            s.counters.iter().map(|c| c.version.as_str()).collect();
        let inner: Element<Message> = if tubes <= 2 {
            let mut col = column![].spacing(0);
            for (k, c) in s.counters.iter().enumerate() {
                col = col.push(
                    mono(format!(
                        "{} {} \u{b7} {} \u{b7} {}{}",
                        tube_name(k), c.path, c.version, c.serial_no,
                        reading(s.latest.get(k).copied().flatten())
                    ))
                    .size(10)
                    .color(if tubes > 1 { self.skin.tube(k) } else { self.skin.dim }),
                );
            }
            col.into()
        } else {
            // The summary, and under it EVERY TUBE'S READING: a rig of nine
            // is where one going quiet is least likely to be noticed.
            column![
                mono(format!(
                    "{} tubes \u{b7} {} \u{b7} {} \u{2026} {}",
                    tubes,
                    firmwares.into_iter().collect::<Vec<_>>().join(", "),
                    s.counters.first().map(|c| c.path.as_str()).unwrap_or(""),
                    s.counters.last().map(|c| c.path.as_str()).unwrap_or("")
                ))
                .size(10)
                .color(self.skin.dim),
                mono(readings_line(&s.latest, tubes)).size(10).color(self.skin.dim),
            ]
            .spacing(0)
            .into()
        };
        // THE NAMEPLATE GOES IN THE CORNER, out of the way of everything that
        // changes. It is the one line on the panel that never does.
        let who: Element<Message> = row![
            inner,
            Space::new().width(Fill),
            column![
                Space::new().height(2.0),
                mono(NAMEPLATE).size(9).color(self.skin.faint),
            ],
        ]
        .into();

        // ---- the dials --------------------------------------------------
        //
        // EVENS ON THE LEFT FACE, ODDS ON THE RIGHT. With one counter there
        // is one face and one needle; with two, a face each; with nine, five
        // needles on the left and four on the right. Needles on one face
        // share a scale, because the only question several tubes in one room
        // raise is whether they agree, and two angles can only be compared
        // when they mean the same thing.
        // ONE METER RAW, ONE METER COLLECTED. The left face carries a needle
        // per tube -- every input, in its own colour -- so a tube that has
        // wandered off is a needle that has wandered off. The right face
        // carries ONE needle and answers a different question, and neither
        // answers the other: the first is "do they agree?", the second is
        // "what is the room doing?".
        //
        // THE COLLECTED FACE IS A REAL INSTRUMENT AND CARRIES THREE TIME
        // CONSTANTS, which is what a dial can show and a number cannot:
        //
        //   the needle    three seconds, with mass -- see `Ballistic`
        //   the pointer   half a minute, the same window as the big number
        //   the arcs      where the needle has been over the last half
        //                 minute and minute -- see `Drift`
        //
        // Three seconds and not one because one second of one tube is a
        // handful of arrivals, and a needle drawn from it is drawing the
        // counting statistics rather than the room. The one-second figure has
        // not gone anywhere -- it is the caption under the face, where a
        // jumpy number belongs.
        //
        // They share a scale, because two dials that do not are two dials
        // that cannot be compared, which is the only reason to draw them side
        // by side.
        let m = &self.meters;
        let faces: Vec<Face> = vec![
            Face {
                needles: (0..tubes).map(|k| (k, s.per.get(k).copied().flatten())).collect(),
                range30: None,
                range60: None,
                pointer: None,
                weight: NEEDLE_RAW,
            },
            Face {
                // Where the needle IS, not where it is heading. Drawing the
                // target instead would make the mass invisible, which is the
                // whole of what it is for.
                needles: vec![(usize::MAX, m.needle)],
                range30: m.range30,
                range60: m.range60,
                pointer: m.live30,
                weight: NEEDLE_HELD,
            },
        ];

        let chart = canvas(Chart {
            skin: self.skin.clone(),
            cluster: band_h,
            scale,
            strip_scale: self.strip_scale,
            knee: knee_of(&s.averages),
            dials: faces.clone(),
            strip: s.strip.clone(),
            sources: s.sources.clone(),
            // The interleave is of the tubes that are answering: with one
            // left there is no such tier, and the last is a tier of seconds.
            tubes: s.live,
            every: s.every,
            n: s.samples,
            layers: s.layers.clone(),
            falls,
            fall: s.fall.clone(),
            fall_made: s.fall_made,
            fall_age: s.fall_age,
            fall_luck: s.fall_luck,
            hover: self.hover,
            days: s.days.clone(),
            months: s.months.clone(),
            long_made: s.long_made,
            day_lines,
            month_lines,
            tiles: tiles.clone(),
            thermos: thermos.clone(),
            lettered: tubes > 1,
            temp_h,
            temp_open: open.map(|(k, _)| k),
            drums: s.drums.clone(),
            drums_made: s.drums_made,
        })
        .width(Fill)
        .height(Fill);

        // The numerals that belong on the faces: what the face reads in the
        // lower half of it, and which tubes are on it under that.
        let mut dial_faces = row![].spacing(0);
        for (fi, face) in faces.iter().enumerate() {
            let live: Vec<f64> = face.needles.iter().filter_map(|(_, v)| *v).collect();
            let mean = (!live.is_empty())
                .then(|| live.iter().sum::<f64>() / live.len() as f64);
            // WHAT THE FACE READS, IN DIGITS, under the needle. The raw
            // face reads the mean of its needles; the collected face reads
            // the three seconds the needle is pointing at -- the number the
            // needle is FOR, so that the angle and the digits can never
            // disagree.
            let reads = if fi == 0 { mean } else { m.live3 };
            let caption: Element<Message> = if fi == 0 {
                let mut letters = row![].spacing(3);
                for (k, _) in face.needles.iter().take(10) {
                    letters = letters.push(
                        mono(tube_name(*k)).size(9).color(self.skin.tube(*k)),
                    );
                }
                letters.into()
            } else {
                // THE TWO FIGURES THE NEEDLE IS NOT. The one-second reading
                // is the fastest thing the panel knows and it is no longer on
                // the needle -- printed, which is where a number that jumps
                // several times a second belongs -- and the half minute is
                // where the chrome pointer is sitting. Labelled, because
                // three bare numbers under a dial are a puzzle.
                row![
                    mono("1s").size(9).color(self.skin.faint),
                    mono(match m.live {
                        Some(v) => format!("{:.0}", v),
                        None => "--".into(),
                    })
                    .size(9)
                    .color(Color { a: 0.9, ..self.skin.dim }),
                    mono("\u{b7}").size(9).color(self.skin.faint),
                    mono(format!("{}s", POINTER_SPAN as i64))
                        .size(9)
                        .color(self.skin.faint),
                    mono(match m.live30 {
                        Some(v) => format!("{:.0}", v),
                        None => "--".into(),
                    })
                    .size(9)
                    .color(Color { a: 0.95, ..self.skin.bezel }),
                ]
                .spacing(3)
                .into()
            };
            dial_faces = dial_faces.push(
                container(
                    column![
                        // ON THE FACE: the reading, and nothing else. A gauge
                        // face carries the number the needle is pointing at;
                        // everything that explains it goes on the plate.
                        Space::new().height(DIAL_TEXT_TOP * scale),
                        mono(match reads {
                            Some(v) => format!("{:.0}", v),
                            None => "--".into(),
                        })
                        .size(18.0 * scale)
                        .color(reads.map(|v| self.skin.colour(band(v))).unwrap_or(self.skin.dim)),
                        // Down to the nameplate, clear of the bezel.
                        Space::new().height(
                            ((DIAL_PLATE_TOP - DIAL_TEXT_TOP) * scale - 22.0 * scale)
                                .max(0.0),
                        ),
                        caption,
                        // What this face is reading, and over what. The
                        // collected one adds where it has been, which is what
                        // the two arcs outside the bands are drawing.
                        mono(if fi == 0 {
                            format!("raw \u{b7} {}s", HEADLINE as i64)
                        } else {
                            match m.range30 {
                                Some((l, h)) => format!(
                                    "{}s held \u{b7} {:.0}\u{2013}{:.0}",
                                    NEEDLE_SPAN as i64, l, h
                                ),
                                None => format!("{}s held", NEEDLE_SPAN as i64),
                            }
                        })
                        .size(9)
                        .color(self.skin.faint),
                    ]
                    .spacing(0)
                    .align_x(iced::Center),
                )
                .width(Length::Fixed(dial_w))
                .align_x(iced::Center),
            );
        }

        // ---- the dense numeric block, beside the dials -----------------
        let mut windows = column![].spacing(0);
        for (span, avg, sd) in &s.averages {
            let label = mono(format!("{:>6}s", *span as i64)).size(10).color(self.skin.dim);
            let body: Element<Message> = match avg {
                Some(cpm) => row![
                    mono(format!("{:>8.1}", cpm)).size(10).color(self.skin.colour(band(*cpm))),
                    mono(format!("{:>8.3}", cpm / self.cpm_per_usvh)).size(10).color(self.skin.dim),
                    mono(match sd {
                        // A WINDOW THAT IS FULL SAYS HOW WELL IT KNOWS ITS
                        // NUMBER. The long ones are the precise ones, and
                        // without this the only visible difference between
                        // the 3-second figure and the working-day figure is
                        // that one of them jumps about.
                        Some(sd) if *cpm > 0.0 => format!("{:>6.1}%", 100.0 * sd / cpm),
                        _ => String::new(),
                    })
                    .size(10)
                    .color(self.skin.faint),
                ]
                .spacing(5)
                .into(),
                None => mono(format!(
                    "  filling {:>6}s",
                    (span - s.elapsed).max(0.0).round() as i64
                ))
                .size(10)
                .color(self.skin.faint)
                .into(),
            };
            windows = windows.push(row![label, body].spacing(6));
        }

        // EVERY TUBE'S OWN NUMBER, in its own colour, chunked so that nine of
        // them are three short rows and not one that runs off the panel. The
        // needles say the same thing at a glance; this is for reading off.
        let mut per_grid = column![].spacing(0);
        if tubes > 1 {
            for chunk in (0..tubes).collect::<Vec<_>>().chunks(5) {
                let mut line = row![].spacing(7);
                for k in chunk {
                    line = line.push(
                        mono(match s.per.get(*k).copied().flatten() {
                            Some(v) => format!("{} {:>5.0}", tube_name(*k), v),
                            None => format!("{}    --", tube_name(*k)),
                        })
                        .size(10)
                        .color(self.skin.tube(*k)),
                    );
                }
                per_grid = per_grid.push(line);
            }
        }

        let numbers = column![
            row![
                text(match s.headline {
                    Some(v) => format!("{:.0}", v),
                    None => "--".into(),
                })
                .size(42)
                .font(MONO)
                .color(tint),
                column![
                    Space::new().height(12.0),
                    mono(match (s.headline, s.headline_sigma) {
                        (Some(v), Some(sd)) if v > 0.0 =>
                            format!("CPM \u{b1}{:.0} ({:.1}%)", sd, 100.0 * sd / v),
                        _ => "CPM".into(),
                    })
                    .size(11)
                    .color(self.skin.dim),
                    mono(match s.headline {
                        Some(v) => format!("{:.3} uSv/h", v / self.cpm_per_usvh),
                        None => "-- uSv/h".into(),
                    })
                    .size(11)
                    .color(self.skin.dim),
                ]
                .spacing(0),
            ]
            .spacing(8),
            windows,
            per_grid,
            mono(format!(
                "now {:<4} run {} in {}s{}",
                s.now,
                s.total,
                s.elapsed.round() as i64,
                match (tubes, s.live, s.phase) {
                    (1, _, _) => String::new(),
                    (n, live, _) if live < n => format!("  {} of {} tubes averaged", live, n),
                    (n, _, Some(p)) => format!("  {} tubes {}", n, phase_note(p, n)),
                    (n, _, None) => format!("  {} tubes averaged", n),
                }
            ))
            .size(10)
            .color(self.skin.faint),
        ]
        .spacing(1);

        // THE KEY TO THE COLOURS IS NOT PRINTED HERE ANY MORE. It was a line
        // under the dials -- the range, and each band's name and floor in
        // its own colour -- and in half a screen it cost the strip a row to
        // say what the README says once. The bands are where they were, on
        // every dial and every bar; `Band` has their names.

        // ---- the cascade captions, over the tiers they describe ---------
        //
        // A CAPTION HAS TO FIT ITS OWN TIER, and the tiers are no longer the
        // same width as each other. It used to be a count -- more than five
        // tiers and every caption went terse -- which was right while every
        // tier was an equal share and became wrong the moment the interleave
        // was capped to four seconds of it: five tiers, so every caption took
        // the long form, and the narrow one wrapped "F 1/2s/bar . 4s" over
        // three lines onto the bars it was labelling.
        //
        // So each caption is measured against the pixels ITS tier has, and
        // takes the longest of three forms that fits. The tier that gets a
        // twentieth of the width says the one thing that cannot be inferred
        // -- how much time a bar holds -- and the wide ones still say the
        // rest.
        let total: usize = s.strip.iter().map(|t| t.columns).sum::<usize>().max(1);
        // The canvas's width, which is the window's less the padding either
        // side. A caption that is a little conservative costs nothing; one
        // that wraps lands on the chart.
        let panel_w = (self.size.width - 22.0).max(80.0);
        let mut caps = row![].spacing(0);
        for (ti, t) in s.strip.iter().enumerate() {
            let room = panel_w * t.columns as f32 / total as f32;
            let bar = bar_seconds(t.seconds);
            let long = format!(
                "{}{}s/bar \u{b7} {}",
                if ti == 0 { "" } else { "F " },
                bar,
                span_words(t.columns as f64 * t.seconds)
            );
            let mid = format!("{}s/bar", bar);
            let short = format!("{}s", bar);
            // DejaVu Sans Mono advances 0.602 em, and a little over that
            // here so a caption never sits flush against its neighbour.
            let fits = |text: &str, size: f32| text.chars().count() as f32 * size * 0.63 <= room;
            let (text, size) = if fits(&long, 10.0) {
                (long, 10)
            } else if fits(&mid, 10.0) {
                (mid, 10)
            } else if fits(&short, 9.0) {
                (short, 9)
            } else {
                (String::new(), 9)
            };
            caps = caps.push(
                container(mono(text).size(size).color(self.skin.dim))
                    .width(Length::FillPortion(t.columns as u16)),
            );
        }

        // EVERYTHING WITH LETTERS IN IT GOES OVER THE TOP. The panel is one
        // canvas because only the last canvas in a view is drawn here, and a
        // canvas cannot contain text at all, so the readouts and the captions
        // are widgets in a stack above it -- laid out by the same engine as
        // the rest, at the same sizes, in the same font.
        // FILL, SAID OUT LOUD. A `stack` is Shrink by default and its base
        // layer here is a canvas that is Fill, so the column above measured
        // this as a shrinking child, handed it the whole of the remaining
        // height to measure itself against, and got back a panel as tall as
        // everything left -- which then drew over the emission line and the
        // clock under it. Visible only on a short window, because a tall one
        // has height to spare either way; the committed 560x400 screenshot
        // has the cascade running behind both lines.
        //
        // Declaring the height makes it a filling child of a filling column,
        // which is what it always was, and the space is shared instead of
        // taken.
        // ---- the spectrum's axis and its verdict ------------------------
        //
        // A CAPTION AT THE LEFT OF EVERY STRETCH, which is the period that
        // stretch begins at, and one at the far right for where the axis
        // ends. The stretches are as wide here as they are on the canvas,
        // by the same shares, so a caption stands under the cut it names.
        let (shortest, longest) = ladder_ends(&s.layers);
        let cut = stretches(period_floor(shortest, longest), longest);
        let mut axis = row![].spacing(0);
        for (k, st) in cut.iter().enumerate() {
            let share = (((st.right - st.left) * 1000.0).round() as u16).max(1);
            let begins = mono(span_words(st.long))
                .size(10)
                .wrapping(text::Wrapping::None)
                .color(self.skin.dim);
            axis = axis.push(if k + 1 < cut.len() {
                container(begins).width(Length::FillPortion(share))
            } else {
                container(row![
                    begins,
                    Space::new().width(Fill),
                    mono(if falls {
                        format!(
                            "period \u{b7} log \u{b7} ink {}",
                            match self.strip_scale.ink {
                                Ink::Loudest => "loudest",
                                Ink::Capped => "capped",
                            }
                        )
                    } else {
                        "period \u{b7} log".to_string()
                    })
                    .size(10)
                    .wrapping(text::Wrapping::None)
                    .color(self.skin.faint),
                    Space::new().width(Fill),
                    mono(span_words(st.short)).size(10).color(self.skin.dim),
                ])
                .width(Length::FillPortion(share))
            });
        }

        // ---- the strip's scale, its ticks, and what is over its top ----
        //
        // THREE KINDS OF WORDS ON THE COUNTS, in a layer of their own over
        // the canvas, as every word on this panel is. In the top-left
        // corner, which mode the scale is in, how the bars are lifted, and
        // what the top is in CPM -- "settling" while a held top is still on
        // its way down. At the right edge, each tick's CPM, straddling the
        // line the canvas drew for it. And over the tallest bar the top has
        // cut short, its value, with how many others there are.
        //
        // UNDER THE CAPTIONS, by the arithmetic the pointer's words use: a
        // space as tall as the dials, the ground and the two caption rows,
        // and then the counts' share. A tick's words are put across its line
        // in that share by two portions solved for its height -- see
        // `tick_portions` -- and one under the captions is held at the head
        // of the share.
        let sc = self.strip_scale;
        let knee = knee_of(&s.averages);
        let top_v = sc.top.max(1e-9);
        // The counts' share in pixels, as near as the window can say: the
        // same estimate the long papers are given their lines by.
        let counts_px = (chart_room(self.size.height, band_h) - temp_h)
            * (100 - ground_parts(falls)) as f32
            / 100.0;
        let plate = self.skin.bg;
        let plated = move |words: String, ink: Color| {
            // ADVANCED SHAPING, FOR THE CARET. These words begin with U+25B2,
            // and basic shaping takes every glyph from the one face it was
            // given: where that face is not DejaVu Sans Mono -- a Mac, which
            // has none, and falls back to a face without the geometric
            // shapes -- the label drew as its empty plate and nothing in it.
            // Advanced shaping finds the glyph in whichever installed face
            // has it.
            container(
                mono(words)
                    .size(9)
                    .wrapping(text::Wrapping::None)
                    .shaping(text::Shaping::Advanced)
                    .color(ink),
            )
                .padding([0, 3])
                .style(move |_| container::Style {
                    background: Some(Color { a: 0.78, ..plate }.into()),
                    border: iced::Border { radius: 2.0.into(), ..iced::Border::default() },
                    ..container::Style::default()
                })
        };
        let corner_words = format!(
            "{} \u{b7} {} \u{b7} top {} CPM{}",
            sc.mode.name(),
            sc.mapping.name(),
            cpm_words(top_v),
            if sc.settling() { " \u{b7} settling" } else { "" }
        );
        let corner_w = corner_words.chars().count() as f32 * 9.0 * ADVANCE + 8.0;
        let corner = plated(corner_words, self.skin.dim);
        let mut tick_layers = stack![].width(Fill).height(Fill);
        for v in strip_ticks(top_v, sc.mapping, knee) {
            let f = lift(v, top_v, sc.mapping, knee);
            let (above, below) = tick_portions(f, counts_px, TICK_WORDS_H);
            tick_layers = tick_layers.push(
                column![
                    Space::new().height(Length::FillPortion(above.max(1))),
                    row![Space::new().width(Fill), plated(cpm_words(v), self.skin.faint)]
                        .height(Length::Fixed(TICK_WORDS_H)),
                    Space::new().height(Length::FillPortion(below.max(1))),
                ]
                .height(Fill),
            );
        }
        // The tallest bar over the top, where it is across the panel.
        let bar_w = panel_w / s.strip.iter().map(|t| t.columns).sum::<usize>().max(1) as f32;
        let mut over_top: Option<(f64, f32)> = None;
        let mut over_count = 0usize;
        let mut before = 0usize;
        for t in &s.strip {
            for (i, v) in t.values.iter().enumerate() {
                if let Some(v) = v.filter(|v| clipped(*v, top_v)) {
                    over_count += 1;
                    if over_top.is_none_or(|(w, _)| v > w) {
                        over_top = Some((v, (before + i) as f32 * bar_w + bar_w / 2.0));
                    }
                }
            }
            before += t.columns;
        }
        let clipped_words: Element<Message> = match over_top {
            Some((v, x)) => {
                let words = if over_count > 1 {
                    format!("\u{25b2} {} CPM, {} over", cpm_words(v), over_count)
                } else {
                    format!("\u{25b2} {} CPM", cpm_words(v))
                };
                let wide = words.chars().count() as f32 * 9.0 * ADVANCE + 8.0;
                let left = if x + wide <= panel_w { (x - 4.0).max(0.0) } else { (x - wide).max(0.0) };
                // A line under the corner's words if they would cover them.
                let down = if left < corner_w + 4.0 { ROW_H } else { 0.0 };
                column![
                    Space::new().height(Length::Fixed(down)),
                    row![Space::new().width(Length::Fixed(left)), plated(words, self.skin.warn)],
                ]
                .into()
            }
            None => Space::new().into(),
        };
        let strip_words: Element<Message> = column![
            Space::new().height(Length::Fixed(band_h + temp_h)),
            Space::new().height(Length::FillPortion(ground_parts(falls))),
            Space::new().height(Length::Fixed(2.0 * ROW_H)),
            container(stack![tick_layers, column![corner], clipped_words].width(Fill).height(Fill))
                .height(Length::FillPortion(100 - ground_parts(falls))),
        ]
        .into();

        // ---- what the pointer is over ----------------------------------
        //
        // A LINE OF WORDS AT THE HEAD OF THE STRIP, beside the bar they are
        // about, and a circle on the trend line there, which the canvas
        // draws. Words cannot go in the canvas, so they are a third layer
        // over it: a space as tall as the dials and the captions, then a
        // space as wide as the pointer is far across, then the words. On
        // the right of the panel they are set to the left of the pointer,
        // so the edge does not cut them off.
        let panel_w = (self.size.width - 22.0).max(80.0);
        let hover: Element<Message> = match self
            .hover
            .and_then(|p| Some((p, bar_at(&s.strip, p.x, panel_w)?)))
            .and_then(|(p, at)| Some((p, hover_words(&s.strip, s.strip_end, s.strip_shift, at)?)))
        {
            Some((p, words)) => {
                let wide = words.chars().count() as f32 * 10.0 * ADVANCE + 10.0;
                let left = if p.x + 10.0 + wide <= panel_w {
                    p.x + 10.0
                } else {
                    (p.x - 10.0 - wide).max(0.0)
                };
                let (ground, edge) = (self.skin.bg, self.skin.faint);
                // Under the counts' captions, by the arithmetic the column
                // beside this one is laid out by: see `regions`.
                column![
                    Space::new().height(Length::Fixed(band_h + temp_h)),
                    Space::new().height(Length::FillPortion(ground_parts(falls))),
                    Space::new().height(Length::Fixed(2.0 * ROW_H + 1.0)),
                    container(row![
                        Space::new().width(Length::Fixed(left)),
                        container(
                            mono(words)
                                .size(10)
                                .wrapping(text::Wrapping::None)
                                .color(self.skin.fg)
                        )
                        .padding([1, 4])
                        .style(move |_| container::Style {
                            background: Some(Color { a: 0.92, ..ground }.into()),
                            border: iced::Border {
                                color: edge,
                                width: 1.0,
                                radius: 3.0.into(),
                            },
                            ..container::Style::default()
                        }),
                    ])
                    .height(Length::FillPortion(100 - ground_parts(falls))),
                ]
                .into()
            }
            None => Space::new().into(),
        };

        // ---- the thermometers' readings ----------------------------------
        //
        // BESIDE THE GLASS, AT THE HEIGHT OF THE COLUMN, both ways: the
        // Fahrenheit the scale is in, and under it the Celsius the counter
        // gave. The scale's two ends are named and the tens between them
        // are ticks. A layer of its own over the canvas, set against the
        // right edge as the canvas sets the glass: see `thermo_slot`.
        let mut glasses = row![Space::new().width(Fill)].spacing(0);
        for (_, celsius) in &thermos {
            // The two lines are about the column's top, and kept between
            // the names of the scale's ends.
            let above = (thermo_level(*celsius) - 2.0 - ROW_H).clamp(0.0, THERMO_H - 4.0 * ROW_H);
            glasses = glasses.push(
                container(
                    column![
                        mono(format!("{:.0}", THERMO_HIGH_F)).size(8).color(self.skin.faint),
                        Space::new().height(Length::Fixed(above)),
                        mono(format!("{:.1}\u{b0}F", fahrenheit(*celsius)))
                            .size(9)
                            .wrapping(text::Wrapping::None)
                            .color(self.skin.fg),
                        mono(format!("{:.1}\u{b0}C", celsius))
                            .size(9)
                            .wrapping(text::Wrapping::None)
                            .color(self.skin.dim),
                        Space::new().height(Fill),
                        mono(format!("{:.0}", THERMO_LOW_F)).size(8).color(self.skin.faint),
                        Space::new().height(Length::Fixed(THERMO_H - THERMO_FOOT - 6.0)),
                    ]
                    .spacing(0),
                )
                .padding(iced::Padding { top: 2.0, right: 0.0, bottom: 0.0, left: THERMO_X + 9.0 })
                .width(Length::Fixed(THERMO_W))
                .height(Length::Fixed(THERMO_H + 2.0)),
            );
        }
        let glasses: Element<Message> =
            if thermos.is_empty() { Space::new().into() } else { glasses.into() };

        // ---- the temperature drum's words ---------------------------------
        //
        // A LINE OVER THE PAPER saying whose it is and what a track is
        // worth; on the paper, at each line's own height, its date on the
        // left and its mean on the right; and the hours under it. The
        // paper is dark in both skins, so its words are light in both.
        let temp_block: Option<Element<Message>> = open.map(|(k, drum)| {
            let paper = (temp_h - 2.0 * ROW_H).max(0.0);
            let pitch = temp_pitch(paper);
            let ink = Color { r: 0.80, g: 0.87, b: 0.84, a: 1.0 };
            // A date for every line while a line is as high as its words;
            // on a shorter paper, for every second or third, today's
            // always among them. EACH IS SET AT ITS OWN LINE'S HEIGHT BY A
            // SPACE OVER IT, and not by giving every line a row as high
            // as a track: a row lower than its words grows to hold them,
            // and every date under it is then a little further down than
            // its line.
            let every = temp_label_every(pitch);
            let mut lines = column![].spacing(0);
            let mut drawn_to = 0.0f32;
            for (j, line) in drum.lines.iter().enumerate().rev() {
                if j % every != 0 {
                    continue;
                }
                let head = (temp_line(paper, j) - ROW_H * 0.5).clamp(drawn_to, (paper - ROW_H).max(drawn_to));
                let near = 1.0 - 0.5 * j as f32 / TEMP_DAYS as f32;
                lines = lines.push(Space::new().height(Length::Fixed(head - drawn_to))).push(
                    row![
                        container(
                            mono(clock::format(line.day + 43200.0, "%m-%d"))
                                .size(9)
                                .wrapping(text::Wrapping::None)
                                .color(Color { a: near, ..ink })
                        )
                        .padding([0, 4])
                        .width(Length::Fixed(TEMP_LEFT)),
                        Space::new().width(Fill),
                        container(
                            mono(line.mean.map(both_ways).unwrap_or_default())
                                .size(9)
                                .wrapping(text::Wrapping::None)
                                .color(Color { a: near, ..ink })
                        )
                        .padding([0, 4])
                        .width(Length::Fixed(TEMP_RIGHT))
                        .align_x(iced::Right),
                    ]
                    .align_y(iced::Center)
                    .height(Length::Fixed(ROW_H)),
                );
                drawn_to = head + ROW_H;
            }
            let name = if tubes > 1 { tube_name(k) } else { String::new() };
            let hour = |h: &'static str| {
                container(mono(h).size(10).color(self.skin.dim)).width(Length::FillPortion(1))
            };
            column![
                container(
                    mono(temp_words(drum, &name, panel_w))
                        .size(10)
                        .wrapping(text::Wrapping::None)
                        .color(self.skin.dim)
                )
                .height(Length::Fixed(ROW_H)),
                container(lines).height(Length::Fixed(paper)),
                row![
                    Space::new().width(Length::Fixed(TEMP_LEFT)),
                    hour("00"),
                    hour("06"),
                    hour("12"),
                    hour("18"),
                    container(mono("24").size(10).color(self.skin.dim))
                        .width(Length::Fixed(TEMP_RIGHT)),
                ]
                .height(Length::Fixed(ROW_H)),
            ]
            .spacing(0)
            .height(Length::Fixed(temp_h))
            .into()
        });

        // ---- the tiles' names ----------------------------------------------
        //
        // TWO WORDS ON EACH, at its head, where the canvas drew it: a space
        // as high as the tile is down the band, a space as wide as the
        // first is across it, and then each name in its tile's width.
        let paper_ink = Color { r: 0.80, g: 0.87, b: 0.84, a: 0.85 };
        let tile_words: Element<Message> = match tiles.first() {
            None => Space::new().into(),
            Some((_, first)) => {
                let mut names = row![Space::new().width(Length::Fixed(first.x))].spacing(0);
                for (what, slot) in &tiles {
                    names = names.push(
                        container(
                            mono(what.name())
                                .size(8)
                                .wrapping(text::Wrapping::None)
                                .color(paper_ink),
                        )
                        .padding(iced::Padding { top: 1.0, right: 0.0, bottom: 0.0, left: 4.0 })
                        .width(Length::Fixed(slot.width + TILE_GAP)),
                    );
                }
                column![Space::new().height(Length::Fixed(first.y)), names].into()
            }
        };

        // ---- the long papers' heads ----------------------------------------
        //
        // THE NAME AND THE AXIS IN ONE STRIP, at the head of each paper: the
        // period the axis begins at and what the paper is at the left, and
        // then each named period over its own hairline, the last against
        // the right edge. The strips are where `papers` puts them, month
        // over day, and the live drum under them says nothing as it never
        // did.
        let plate = shaded(self.skin.bg);
        let head_of = |paper: Paper, rows: &[Option<LongRow>], lines: usize| -> Element<'_, Message> {
            let ends = long_ends(paper, rows);
            let ticks = long_ticks(paper, ends);
            let mut strip = row![].spacing(0);
            for (k, pair) in ticks.windows(2).enumerate() {
                let (from, to) = (
                    long_place(ends, pair[0].0).unwrap_or(0.0),
                    long_place(ends, pair[1].0).unwrap_or(1.0),
                );
                let share = (((to - from) * 1000.0).round() as u16).max(1);
                let words = if k == 0 {
                    long_words(paper, rows, lines, (to - from) * panel_w - 8.0)
                } else {
                    pair[0].1.clone()
                };
                // ON A PLATE OF THE PAPER'S OWN SHADE, no wider than the
                // words: the oldest line shown rises into this strip when
                // it is loud, and the words are read through it otherwise.
                let plated = |words: String| {
                    container(mono(words).size(8).wrapping(text::Wrapping::None).color(paper_ink))
                        .padding([0, 3])
                        .style(move |_| container::Style {
                            background: Some(Color { a: 0.82, ..plate }.into()),
                            ..container::Style::default()
                        })
                };
                strip = strip.push(if k + 2 < ticks.len() {
                    container(plated(words)).width(Length::FillPortion(share))
                } else {
                    container(row![
                        plated(words),
                        Space::new().width(Fill),
                        plated(pair[1].1.clone()),
                    ])
                    .width(Length::FillPortion(share))
                });
            }
            container(strip).height(Length::Fixed(LONG_HEAD)).into()
        };
        // A DATE AT THE LEFT OF EVERY FEW LINES, small and quiet, so how
        // far up the paper is how far back can be read off it: the day of
        // the month on the day paper, the month on the month paper. Each
        // is set at its own line's height by a space over it, as the
        // temperature drum's are, and stands on the line it names.
        let dates_of = |paper: Paper, rows: &[Option<LongRow>], lines: usize| -> Element<'_, Message> {
            let high = long_height(lines) - LONG_HEAD;
            let stamp = if paper == Paper::Day { "%d %b" } else { "%b %Y" };
            let mut dates = column![].spacing(0);
            let mut drawn_to = 0.0f32;
            for k in (0..lines.min(rows.len())).rev() {
                let Some(row) = rows[k].as_ref().filter(|_| k % long_dated(paper) == 0) else { continue };
                // The line is `k` steps over the paper's foot, and the
                // words stand on it.
                let head = high - 1.0 - k as f32 * LONG_STEP - 10.0;
                if head < drawn_to {
                    continue;
                }
                dates = dates.push(Space::new().height(Length::Fixed(head - drawn_to))).push(
                    container(
                        mono(clock::format(row.start + 43200.0, stamp))
                            .size(8)
                            .wrapping(text::Wrapping::None)
                            .color(Color { a: 0.62, ..paper_ink }),
                    )
                    .padding([0, 3])
                    .height(Length::Fixed(10.0))
                    .style(move |_| container::Style {
                        background: Some(Color { a: 0.55, ..plate }.into()),
                        ..container::Style::default()
                    }),
                );
                drawn_to = head + 10.0;
            }
            container(dates).height(Length::Fixed(high)).clip(true).into()
        };
        let mut ground = column![].spacing(0);
        if month_lines > 0 {
            ground = ground
                .push(head_of(Paper::Month, &s.months, month_lines))
                .push(dates_of(Paper::Month, &s.months, month_lines));
        }
        if day_lines > 0 {
            ground = ground
                .push(head_of(Paper::Day, &s.days, day_lines))
                .push(dates_of(Paper::Day, &s.days, day_lines));
        }
        let ground = container(ground)
            .height(Length::FillPortion(ground_parts(falls)))
            .clip(true);

        // THE SAME ARITHMETIC AS THE CANVAS: see `regions`. The dials, the
        // temperature drum when it is open, the ground, the spectrum's
        // axis under it, and the counts with their captions over their
        // head.
        let mut over = column![
            container(row![dial_faces, Space::new().width(6.0), numbers].spacing(0))
                .height(Length::Fixed(band_h)),
        ]
        .spacing(0);
        if let Some(block) = temp_block {
            over = over.push(block);
        }
        let over = over
            .push(ground)
            .push(container(axis).height(Length::Fixed(ROW_H)))
            .push(container(caps).height(Length::Fixed(ROW_H)))
            .push(Space::new().height(Length::FillPortion(100 - ground_parts(falls))));
        let panel = stack![chart, over, glasses, tile_words, strip_words, hover].height(Fill);
        // ---- the clock, the emission and its countdown, on ONE line -----
        //
        // FOUR LINES BECAME ONE, and the panel is denser for it. It used to
        // run: a verdict per spectrum layer, then the hex, then a sentence
        // saying which counter and when and how long until the next one, then
        // the clock on a line of its own. Between them they spent six rows
        // restating things the reader can already see -- the layer colours
        // are on the chart, the serial is at the top of the panel, and "next
        // in 168s" needs neither the word "random" nor a row to itself.
        //
        // LEFT, CENTRE, RIGHT. The clock anchors the left because it is the
        // one thing on the panel that is not about the counter; the hex takes
        // the middle because it is the widest and the thing being read; the
        // countdown sits hard right where a number that only ever decreases
        // belongs. Two `Fill` spacers do the justifying, so it holds at any
        // width.
        //
        // AND NOTHING SAYS "FLAT". The spectrum's own verdict lines are gone
        // and so is the suspect note: flatness is a health check on the
        // source, not a headline, and a panel that spent three rows a second
        // saying a counter was behaving normally was spending them on the
        // least surprising fact it knows. A source that stops looking like
        // decay still marks the emission -- the hex turns warning-coloured --
        // and the audit page and `random --frames` carry the detail.
        //
        // THE KEY IS NEVER BROKEN ACROSS TWO LINES. Side by side with another
        // window this one is half a screen wide, and date, key and countdown
        // together are wider than that: the key wrapped, and took a row from
        // the charts to do it. So the others give way, in the order they can
        // be spared -- see `foot_for` -- and nothing on this line wraps.
        //
        // THE LETTER IS WHOSE KEY IT IS. Every tube earns its own, from its
        // own counts, when its own pool holds 256 bits: a tube that counts
        // three times as fast earns three times as many. The newest is what
        // is shown, so B here is not A left out -- it is B having been the
        // last to finish. They cannot be spaced evenly without holding a
        // key back or drawing one early, and the log has every one of both.
        let countdown = match &s.random {
            // After a line has been drawn, the pool status IS the countdown
            // and needs no label in front of it.
            Some(_) => s.pool.clone(),
            None => format!("random \u{b7} {}", s.pool),
        };
        let foot = foot_for(
            self.size.width - 22.0,
            s.random.as_ref().map(|(_, hex, _, _)| hex.len()),
            countdown.chars().count(),
        );
        let stamp = mono(clock::format(clock::now(), foot.stamp))
            .size(FOOT_SIZE)
            .wrapping(text::Wrapping::None)
            .color(self.skin.faint);
        let countdown = mono(if foot.countdown { countdown } else { String::new() })
            .size(FOOT_SIZE)
            .wrapping(text::Wrapping::None)
            .color(self.skin.faint);
        let emission: Element<Message> = match &s.random {
            Some((who, hex, _at, suspect)) => row![
                mono(format!("{} ", tube_name(*who)))
                    .size(KEY_SIZE)
                    .wrapping(text::Wrapping::None)
                    .color(self.skin.tube(*who)),
                mono(if foot.grouped { entropy::group_hex(hex) } else { hex.clone() })
                    .size(KEY_SIZE)
                    .wrapping(text::Wrapping::None)
                    .color(if *suspect { self.skin.warn } else { self.skin.cyan }),
            ]
            .into(),
            None => Space::new().into(),
        };
        let mut footline = row![].spacing(FOOT_GAP).align_y(iced::Center);
        if !foot.stamp.is_empty() {
            footline = footline.push(stamp).push(Space::new().width(Fill));
        }
        footline = footline.push(emission);
        if foot.countdown {
            footline = footline.push(Space::new().width(Fill)).push(countdown);
        }

        // WHAT GOES FIRST WHEN THERE IS NO ROOM. A tiling compositor will
        // hand this window a quarter of a screen without asking, and
        // everything above was sized as though it would not: the charts are
        // Fill and everything else is fixed, so at 373 pixels the fixed
        // content took the lot and the cascade collapsed to nothing. The
        // charts ARE the instrument -- they are the last thing to go, not the
        // first. So the log table goes, then the axis, in that order, and
        // what is left keeps its shape.
        //
        // THE VERDICT LINES USED TO BE IN THIS LADDER and are not in the
        // panel at all now, which is why there are two thresholds here
        // instead of three. Four rows of the shortest window's content went
        // with them, and the charts have it.
        let room = self.size.height;
        let want_table = room >= 560.0;
        // THE TREND, BY TIER. A column for each tier of the counts, as
        // they stand across the strip, and a row for each thing the trend
        // line says over it: where it is now, its average over the tier,
        // and its highest and lowest. In CPM, as every other rate is. The
        // newest rows of the log used to be here, and the log has them.
        let table: Element<Message> = if !want_table {
            Space::new().into()
        } else {
            // Fewer rows on a shorter window, rather than none.
            // 700 and not 760: a full-height tile on a 800-pixel screen is
            // 756 after the bar and the gaps, and that is the commonest
            // window this will ever be in. A threshold above it would give
            // the short table to the ordinary case.
            let keep = if room >= 700.0 { 4 } else { 2 };
            let by = analysis::trend_by_tier(&s.strip);
            let mut t = column![mono(trend_table_head(&by)).size(9).color(self.skin.faint)].spacing(0);
            for line in trend_table_rows(&by).into_iter().take(keep) {
                t = t.push(mono(line).size(9).color(self.skin.dim));
            }
            t.into()
        };

        container(
            column![
                who,
                panel,
                footline,
                table,
            ]
            .spacing(2),
        )
        .padding(10)
        .into()
    }
}

/// The line under the charts: the sizes it is set in, the gap between its
/// parts, and a character's width as a share of its size in MONO.
const FOOT_SIZE: f32 = 10.0;
const KEY_SIZE: f32 = 11.0;
const FOOT_GAP: f32 = 10.0;
const ADVANCE: f32 = 0.61;

/// What that line has room for.
#[derive(Debug, PartialEq, Clone, Copy)]
struct Foot {
    /// The clock's format: the date and the time, the time, or nothing.
    stamp: &'static str,
    countdown: bool,
    /// The key in eights, with a space between them.
    grouped: bool,
}

/// What fits in `width` beside a key of `key` hex digits, if there is one.
///
/// THE KEY IS WHAT THE LINE IS FOR, so it is the last to be touched. The
/// countdown goes first: it says when this key will be replaced, which
/// nobody copying it needs. Then the date, which the log table has; then the
/// clock; and only then the spaces in the key itself. Narrower than that it
/// runs off the edge, which is still one line.
fn foot_for(width: f32, key: Option<usize>, countdown: usize) -> Foot {
    const DATED: &str = "%Y-%m-%d %H:%M:%S";
    const TIMED: &str = "%H:%M:%S";
    let chars = |n: usize, size: f32| n as f32 * size * ADVANCE;
    let Some(digits) = key else {
        // No key yet: a date and a countdown, which fit in anything.
        return Foot { stamp: DATED, countdown: true, grouped: true };
    };
    let eights = digits + digits.saturating_sub(1) / 8;
    let ladder = [
        Foot { stamp: DATED, countdown: true, grouped: true },
        Foot { stamp: DATED, countdown: false, grouped: true },
        Foot { stamp: TIMED, countdown: false, grouped: true },
        Foot { stamp: "", countdown: false, grouped: true },
        Foot { stamp: "", countdown: false, grouped: false },
    ];
    let needs = |f: &Foot| {
        // The letter and its space, then the key.
        let mut w = chars(2 + if f.grouped { eights } else { digits }, KEY_SIZE);
        if !f.stamp.is_empty() {
            // `%Y-%m-%d %H:%M:%S` prints nineteen characters, `%H:%M:%S` eight.
            let n = if f.stamp == DATED { 19 } else { 8 };
            w += chars(n, FOOT_SIZE) + 2.0 * FOOT_GAP;
        }
        if f.countdown {
            w += chars(countdown, FOOT_SIZE) + 2.0 * FOOT_GAP;
        }
        w
    };
    *ladder.iter().find(|f| needs(f) <= width).unwrap_or(&ladder[4])
}

fn mono(s: impl text::IntoFragment<'static>) -> text::Text<'static> {
    text(s).font(MONO)
}

/// A, B, C: short enough to sit beside a number without crowding it.
fn tube_name(k: usize) -> String {
    format!("{}", (b'A' + (k as u8 % 26)) as char)
}

/// A tube's newest second beside its serial, in counts.
///
/// CPS AND NOT CPM: the second times sixty can only be 0, 60 or 120, which
/// reads as a broken average. The count is the clicks, and it changing is
/// the data arriving.
///
/// THE READING THE INTERLEAVE WAS GIVEN, not an average: what that tube said
/// most recently, so two of them can be seen to agree or not. EMPTY, NOT
/// NOUGHT, for a tube that is not answering -- a nought is a second in which
/// the tube listened and nothing came, and a tube that has stopped has no
/// reading at all. The space is kept, so the line does not move.
fn reading(counts: Option<u32>) -> String {
    match counts {
        Some(c) => format!(" \u{b7} {:>5} CPS", c),
        None => " ".repeat(12),
    }
}

/// Every tube's reading on one line, by its letter: `A     2 CPS   B ...`.
fn readings_line(latest: &[Option<u32>], tubes: usize) -> String {
    (0..tubes)
        .map(|k| format!("{}{}", tube_name(k), reading(latest.get(k).copied().flatten())))
        .collect::<Vec<_>>()
        .join("  ")
}

/// The measured interleave, as the panel says it.
///
/// The arithmetic is `analysis::interleave_quality`, and deliberately not
/// here: the terminal and the exported page report the same number, and a
/// figure that disagreed between them would be the exact class of bug the
/// differential suite exists to catch. This is only the wording.
fn phase_note(gap: f64, tubes: usize) -> String {
    format!(
        "\u{b7} interleave {:.2}s ({:.0}%)",
        gap,
        100.0 * interleave_quality(gap, tubes)
    )
}

/// The head of the trend table: a column for each tier, named by its bar.
fn trend_table_head(by: &[analysis::TierTrend]) -> String {
    let mut line = format!("{:<10}", "trend");
    for t in by {
        line.push_str(&format!("{:>7}", format!("{}s", analysis::bar_seconds(t.seconds))));
    }
    line
}

/// Its rows: now, the average, the high and the low, in CPM; a dash where
/// a tier has nothing measured in it yet.
fn trend_table_rows(by: &[analysis::TierTrend]) -> Vec<String> {
    let cpm = |v: Option<f64>| match v {
        Some(v) => format!("{:>7.1}", v * 60.0),
        None => format!("{:>7}", "-"),
    };
    [
        ("now", by.iter().map(|t| t.newest).collect::<Vec<_>>()),
        ("average", by.iter().map(|t| t.mean).collect()),
        ("high", by.iter().map(|t| t.high).collect()),
        ("low", by.iter().map(|t| t.low).collect()),
    ]
    .into_iter()
    .map(|(name, values)| {
        let mut line = format!("{:<10}", name);
        for v in values {
            line.push_str(&cpm(v));
        }
        line
    })
    .collect()
}


/// Where a dial's needle sits for a reading, as a fraction of its sweep.
///
/// Logarithmic, over a scale that never moves. See DIAL_FLOOR.
fn dial_fraction(value: f64) -> f64 {
    let span = (DIAL_CEIL / DIAL_FLOOR).log10();
    ((value.max(1e-9) / DIAL_FLOOR).log10() / span).clamp(0.0, 1.0)
}

// ------------------------------------------------------------------- chart ---

/// The cascade, and the spectrum overlay under it.
///
/// ONE CANVAS FOR BOTH, AND IT IS NOT A TIDINESS DECISION. On this renderer
/// only the LAST canvas widget in a view is drawn: with the cascade above and
/// the spectrum below, as two widgets, the spectrum appeared and the cascade
/// was an empty box -- a solid fill over its whole area vanished just the
/// same, which is what finally pinned it after an afternoon of blaming the bar
/// arithmetic. Delete the spectrum widget and the cascade came back.
///
/// BARS ONLY, AND NOT ONE CHARACTER OF TEXT, for the same family of reason: a
/// `fill_text` in a canvas program takes that frame's geometry with it. Every
/// caption around these charts is an ordinary text widget.
/// A dial face: every needle on it, and the scale they share.
#[derive(Debug, Clone)]
struct Face {
    /// (tube index, its reading), or (usize::MAX, reading) for the collected
    /// one, which belongs to no single tube.
    needles: Vec<(usize, Option<f64>)>,
    /// The half-minute and minute ranges, on the collecting meter only. The
    /// raw meter has none: a range needs one needle to be the range OF.
    range30: Option<(f64, f64)>,
    range60: Option<(f64, f64)>,
    /// The slow pointer: the half-minute mean, which is the window the big
    /// number is quoted over. Where the needle is going if nothing changes.
    pointer: Option<f64>,
    /// How heavy the needle is. Zero draws the thin stroked kind, which is
    /// what several needles on one face need. See NEEDLE_RAW.
    weight: f32,
}

struct Chart {
    skin: Skin,
    /// The dial band's height, which depends on the tube count and on how
    /// much room the window has. See cluster_h and dial_scale.
    cluster: f32,
    /// How big the faces are drawn, relative to their smallest. The widgets
    /// stacked over them are laid out from the same number.
    scale: f32,
    /// The cascade's scale, held by the window: see `Scale`. And the
    /// room's own rate, which the symlog bends at: see `knee_of`.
    strip_scale: Scale,
    knee: f64,
    dials: Vec<Face>,
    strip: Vec<Tier>,
    /// Which tube the newest samples came from, for the finest tier.
    sources: Vec<u8>,
    tubes: usize,
    every: i64,
    /// Absolute index of the newest sample, for the log-row ticks.
    n: i64,
    layers: Vec<Layer>,
    /// Whether the trail is drawn, and what it is drawn from.
    falls: bool,
    fall: Arc<Vec<analysis::TrailRow>>,
    fall_made: u64,
    fall_age: usize,
    fall_luck: f32,
    /// Where the pointer is on the canvas, when it is on it.
    hover: Option<iced::Point>,
    /// The long papers: every line each has, how many times they have been
    /// read, and how many lines of each are open on the ground.
    days: Arc<Vec<Option<LongRow>>>,
    months: Arc<Vec<Option<LongRow>>>,
    long_made: u64,
    day_lines: usize,
    month_lines: usize,
    /// What is tucked into the dial band, and where: see `tile_slots`.
    tiles: Vec<(Fold, Rectangle)>,
    /// The thermometers: which counter each is, and its degrees Celsius;
    /// and whether there is more than one counter to tell apart.
    thermos: Vec<(usize, f64)>,
    lettered: bool,
    /// The temperature drum: how high it is, whose is open, and all of
    /// them, with how many times they have been made.
    temp_h: f32,
    temp_open: Option<usize>,
    drums: Arc<Vec<Option<TempDrum>>>,
    drums_made: u64,
}

/// Everything the long papers and the tiles are drawn from, as numbers
/// that are the same exactly when the drawing would be.
type LongKey = (u64, u64, usize, usize, Vec<(Fold, [u32; 4])>);

/// What the canvas keeps between one drawing and the next.
///
/// THE TRAIL IS FIVE THOUSAND LINES AND CHANGES ONCE A SECOND; the needles
/// are a dozen and change twelve times. Drawn together the five thousand
/// were drawn twelve times a second to move a needle, which a graphics
/// card does not notice and the software renderer in a virtual machine
/// does. So the trail is kept, and drawn again only when a second has
/// passed over it or the axis it is drawn on has grown.
#[derive(Default)]
struct Kept {
    fall: canvas::Cache,
    /// Which row was newest, how old it was, how far the axis went, and how
    /// high the live drum's part of the ground was, when that was drawn.
    of: std::cell::Cell<(u64, usize, usize, u32)>,
    /// The temperature drum, kept for the same reason: which making of
    /// the drums, and whose, was drawn.
    temp: canvas::Cache,
    temp_of: std::cell::Cell<(u64, Option<usize>)>,
    /// The long papers and the tiles, which change every few minutes or
    /// at a click: what was drawn, as `Chart::long_key` says it.
    long: canvas::Cache,
    long_of: std::cell::Cell<Option<LongKey>>,
    /// Where the pointer was last said to be.
    hover: Option<iced::Point>,
}

impl canvas::Program<Message> for Chart {
    type State = Kept;

    /// The pointer, said to the window when it moves: the words about
    /// what it is over are a widget, and the window lays those out.
    fn update(
        &self,
        kept: &mut Kept,
        event: &iced::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let iced::Event::Mouse(mouse) = event else { return None };
        let at = regions(bounds.height, self.cluster, self.falls, self.temp_h);
        // A CLICK ON A THERMOMETER opens its drum or shuts it; a click on a
        // tile opens what it is a miniature of, and a click on an open
        // paper tucks it back. Nothing else on the panel answers a click.
        if matches!(mouse, iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left)) {
            return self
                .pressed(cursor.position_in(bounds)?, bounds)
                .map(canvas::Action::publish);
        }
        // Over the counts, which is where there are bars to be over.
        let counts = at.cascade;
        let now = cursor
            .position_in(bounds)
            .filter(|p| p.y >= counts.0 && p.y <= counts.0 + counts.1);
        if now == kept.hover {
            return None;
        }
        kept.hover = now;
        Some(canvas::Action::publish(Message::Hover(now)))
    }

    fn draw(
        &self,
        kept: &Kept,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        if bounds.width < 40.0 {
            return vec![frame.into_geometry()];
        }
        let at = regions(bounds.height, self.cluster, self.falls, self.temp_h);
        self.cluster(&mut frame);
        self.thermometers(&mut frame, bounds.width);
        self.cascade(&mut frame, bounds, at.cascade);
        // The temperature drum, kept between one reading and the next.
        let mut layers = Vec::new();
        if let Some(drum) = self.temp_open.and_then(|k| self.drums.get(k)?.as_ref()) {
            let of = (self.drums_made, self.temp_open);
            if kept.temp_of.get() != of {
                kept.temp_of.set(of);
                kept.temp.clear();
            }
            layers.push(kept.temp.draw(renderer, bounds.size(), |frame| {
                self.temp_paper(frame, bounds.width, at.temp, drum);
            }));
        }
        // The long papers and the tiles, kept until they are read again.
        let rooms = papers(at.ground, self.day_lines, self.month_lines);
        let of = self.long_key();
        if kept.long_of.take().as_ref() != Some(&of) {
            kept.long.clear();
        }
        kept.long_of.set(Some(of));
        layers.push(kept.long.draw(renderer, bounds.size(), |frame| {
            for (what, slot) in &self.tiles {
                self.tile(frame, *what, *slot);
            }
            if self.falls {
                let across = Rectangle { x: 0.0, y: 0.0, width: bounds.width, height: 0.0 };
                for (rows, paper, room, lines) in [
                    (&self.months, Paper::Month, rooms[0], self.month_lines),
                    (&self.days, Paper::Day, rooms[1], self.day_lines),
                ] {
                    if lines > 0 {
                        let area = Rectangle { y: room.0, height: room.1, ..across };
                        self.long_paper(frame, area, rows, paper, lines, 1.0);
                    }
                }
            }
        }));
        if !self.falls {
            self.spectrum(&mut frame, bounds, at.ground, false);
            layers.push(frame.into_geometry());
            return layers;
        }
        // The trail first and the spectrum over it: the spectrum is the
        // front of the stack.
        let of = (self.fall_made, self.fall_age, ladder_ends(&self.layers).1, rooms[2].1.to_bits());
        if kept.of.get() != of {
            kept.of.set(of);
            kept.fall.clear();
        }
        let trail = kept.fall.draw(renderer, bounds.size(), |frame| {
            self.trail(frame, bounds.width, rooms[2]);
        });
        // The spectrum is drawn on the foot of the ground, on the line
        // the newest row is drawn on, and to the rows' own scale.
        self.spectrum(&mut frame, bounds, at.ground, true);
        layers.push(trail);
        layers.push(frame.into_geometry());
        layers
    }

    /// A hand over what answers a click: a thermometer, a tile, an open
    /// paper.
    fn mouse_interaction(
        &self,
        _kept: &Kept,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> iced::mouse::Interaction {
        match cursor.position_in(bounds).and_then(|p| self.pressed(p, bounds)) {
            Some(_) => iced::mouse::Interaction::Pointer,
            None => iced::mouse::Interaction::default(),
        }
    }
}

impl Chart {
    /// What a click at `p` asks for, if it is on anything that answers one.
    fn pressed(&self, p: iced::Point, bounds: Rectangle) -> Option<Message> {
        if let Some(k) = self.thermo_at(p, bounds.width) {
            return Some(Message::Temp(Some(k)));
        }
        if let Some((what, _)) = self.tiles.iter().find(|(_, slot)| slot.contains(p)) {
            return Some(Message::Fold(*what));
        }
        let at = regions(bounds.height, self.cluster, self.falls, self.temp_h);
        let within = |room: (f32, f32)| room.1 > 0.0 && p.y >= room.0 && p.y < room.0 + room.1;
        if within(at.temp) {
            return self.temp_open.map(|k| Message::Temp(Some(k)));
        }
        if !self.falls {
            return None;
        }
        let rooms = papers(at.ground, self.day_lines, self.month_lines);
        if within(rooms[0]) {
            return Some(Message::Fold(Fold::Months));
        }
        within(rooms[1]).then_some(Message::Fold(Fold::Days))
    }

    /// What the long papers and the tiles were drawn from. See `LongKey`.
    fn long_key(&self) -> LongKey {
        (
            self.long_made,
            self.drums_made,
            self.day_lines,
            self.month_lines,
            self.tiles
                .iter()
                .map(|(what, r)| {
                    (*what, [r.x.to_bits(), r.y.to_bits(), r.width.to_bits(), r.height.to_bits()])
                })
                .collect(),
        )
    }

    /// A tile in the dial band: the paper it stands for, small.
    ///
    /// THE SAME DRAWING AT A SMALLER SIZE, and not a picture of it: the
    /// day tile is every day there is, drawn by what draws the day paper,
    /// with a thinner pen and its lines closer; the temperature's is its
    /// ten days. It is to be read as a texture -- a stripe down the day
    /// tile is the same stripe the open paper has -- and its two words say
    /// which it is.
    fn tile(&self, frame: &mut canvas::Frame, what: Fold, slot: Rectangle) {
        use canvas::{Path, Stroke};
        frame.fill_rectangle(slot.position(), slot.size(), shaded(self.skin.bg));
        // Under the two words, and a hair inside the rim.
        let inner = Rectangle {
            x: slot.x + 2.0,
            y: slot.y + 11.0,
            width: slot.width - 4.0,
            height: slot.height - 13.0,
        };
        match what {
            Fold::Days => {
                self.long_paper(frame, inner, &self.days, Paper::Day, long_have(&self.days), 0.0)
            }
            Fold::Months => {
                self.long_paper(frame, inner, &self.months, Paper::Month, long_have(&self.months), 0.0)
            }
            Fold::Temp => {
                if let Some(drum) = self.drums.iter().flatten().next() {
                    self.temp_lines(frame, inner, drum, 0.55);
                }
            }
        }
        frame.stroke(
            &Path::rectangle(slot.position(), slot.size()),
            Stroke::default().with_width(1.0).with_color(Color { a: 0.35, ..self.skin.bezel }),
        );
    }

    /// A long paper: a line of spectrum a day, or a month, the newest at
    /// its foot and the older ones stepping up and away.
    ///
    /// THE LIVE DRUM'S PAPER AND PEN, over a longer axis. The ground is
    /// the same shaded one; a line rises from its own baseline by
    /// `analysis::gain` against the loudest thing on the paper; it is
    /// stroked in runs of one shade, in `heat` at the width `pen` gives,
    /// with the glow under what is over the luck line; and it puts the
    /// ground back under itself, so the line in front hides what is behind
    /// it. A band's 1.0 is what chance puts there, as a bin's is on the
    /// live drum, so green and hot mean on this paper what they mean on
    /// that one.
    ///
    /// A LINE NOT YET FINISHED IS DRAWN OVER THE PERIODS IT HAS and no
    /// further: today's reaches leftwards as the day goes on. A SPAN WITH
    /// NO RECORD IS AN EMPTY TRACK, ruled very faintly, so the paper does
    /// not close up over a break. A line made from part of its span is
    /// fainter by how much of it was missing.
    ///
    /// `full` is 1.0 for the paper on the ground, which has its hairline,
    /// the rules down it at the named periods and the strip at its head
    /// left clear for them; and 0.0 for a tile, which has only the lines,
    /// as many as it has, closer together and in a thinner pen.
    fn long_paper(
        &self,
        frame: &mut canvas::Frame,
        area: Rectangle,
        rows: &[Option<LongRow>],
        paper: Paper,
        lines: usize,
        full: f32,
    ) {
        use canvas::{path::Builder, Stroke};
        let lines = lines.min(rows.len());
        if lines == 0 || area.height < 4.0 || area.width < 8.0 {
            return;
        }
        let whole = full > 0.5;
        let ends = long_ends(paper, rows);
        let ground = shaded(self.skin.bg);
        let (top, foot) = (area.y, area.y + area.height);
        if whole {
            frame.fill_rectangle(area.position(), area.size(), ground);
            for (period, _) in long_ticks(paper, ends) {
                let Some(x) = long_place(ends, period) else { continue };
                frame.fill_rectangle(
                    iced::Point::new((area.x + x * (area.width - 1.0)).floor(), top),
                    iced::Size::new(1.0, area.height),
                    Color { a: 0.07, ..Color::WHITE },
                );
            }
            frame.fill_rectangle(
                iced::Point::new(area.x, top),
                iced::Size::new(area.width, 1.0),
                Color { a: 0.22, ..Color::WHITE },
            );
        }
        // On the ground the lines are `LONG_STEP` apart under the head; in
        // a tile they share its height, and rise by as much less.
        let (step, reach, thin) = if whole {
            (LONG_STEP, LONG_REACH, 1.0)
        } else {
            let step = (area.height / (lines as f32 + 1.5)).min(area.height / 3.0);
            (step, (step * 3.0).clamp(4.0, area.height * 0.6), 0.6)
        };
        let shown = &rows[..lines];
        let loudest = shown
            .iter()
            .flatten()
            .flat_map(|r| r.bands.iter())
            .filter(|b| long_place(ends, b.0 as f64).is_some())
            .map(|b| b.1)
            .fold(LONG_LUCK * 1.5, f32::max) as f64;
        let hot = shade_of(LONG_LUCK, LONG_LUCK);
        for (k, row) in shown.iter().enumerate().rev() {
            let line = foot - 1.0 - k as f32 * step;
            if line < top {
                continue;
            }
            let Some(row) = row else {
                frame.fill_rectangle(
                    iced::Point::new(area.x, line.floor()),
                    iced::Size::new(area.width, 1.0),
                    Color { a: 0.12, ..heat(0) },
                );
                continue;
            };
            let points: Vec<(f32, f32, f32)> = row
                .bands
                .iter()
                .filter_map(|(period, power)| {
                    let x = area.x + long_place(ends, *period as f64)? * area.width;
                    let y = (line - analysis::gain(*power as f64, loudest) as f32 * reach).max(top);
                    Some((x, y, *power))
                })
                .collect();
            if points.len() < 2 {
                continue;
            }
            // The ground, put back under the line.
            let mut under = Builder::new();
            under.move_to(iced::Point::new(points[0].0, line));
            for (x, y, _) in &points {
                under.line_to(iced::Point::new(*x, *y));
            }
            under.line_to(iced::Point::new(points[points.len() - 1].0, line));
            under.close();
            frame.fill(&under.build(), ground);

            let away = k as f32 / lines.max(1) as f32;
            let alpha = (0.55 + 0.45 * row.covered.clamp(0.0, 1.0)) * (1.0 - 0.35 * away);
            let mut shades: Vec<Option<Builder>> = (0..SHADES).map(|_| None).collect();
            for pair in points.windows(2) {
                let ((x0, y0, p0), (x1, y1, p1)) = (pair[0], pair[1]);
                let b = shades[shade_of(p0.max(p1), LONG_LUCK)].get_or_insert_with(Builder::new);
                b.move_to(iced::Point::new(x0, y0));
                b.line_to(iced::Point::new(x1, y1));
            }
            for (shade, b) in shades.into_iter().enumerate() {
                let Some(b) = b else { continue };
                let (path, ink, wide) = (b.build(), heat(shade), pen(shade) * thin);
                if shade >= hot && whole {
                    frame.stroke(
                        &path,
                        Stroke::default()
                            .with_width(wide + 3.0)
                            .with_color(Color { a: 0.22 * alpha, ..ink }),
                    );
                }
                frame.stroke(
                    &path,
                    Stroke::default().with_width(wide).with_color(Color { a: alpha, ..ink }),
                );
            }
        }
    }

    /// Which counter's thermometer a point of the canvas is on.
    fn thermo_at(&self, p: iced::Point, width: f32) -> Option<usize> {
        let n = self.thermos.len();
        self.thermos
            .iter()
            .enumerate()
            .find(|(i, _)| thermo_slot(width, *i, n).contains(p))
            .map(|(_, (k, _))| *k)
    }

    /// The thermometers, in a row against the right of the dial band.
    ///
    /// A GLASS, A COLUMN AND A SCALE, and the scale never moves: 50 F at
    /// the foot and 100 F at the top, a room from cold to hot, with a tick
    /// at every ten. The column is in the pen's colours, by how far up the
    /// scale it stands -- green in a room as rooms are, yellow in a warm
    /// one, red near the top -- so the glass and the drum it opens are one
    /// instrument. A reading off either end stands at that end. The glass
    /// whose drum is open has a brighter rim.
    fn thermometers(&self, frame: &mut canvas::Frame, width: f32) {
        use canvas::{Path, Stroke};
        let n = self.thermos.len();
        for (i, (k, celsius)) in self.thermos.iter().enumerate() {
            let slot = thermo_slot(width, i, n);
            let x = slot.x + THERMO_X;
            let (top, foot) = (slot.y + THERMO_TOP, slot.y + THERMO_FOOT);
            let bulb = iced::Point::new(x, foot + 8.0);
            let lit = self.temp_open == Some(*k);
            // With several counters the rim is the counter's own colour.
            let rim = if self.lettered { self.skin.tube(*k) } else { self.skin.bezel };
            let rim = Color { a: if lit { 1.0 } else { 0.55 }, ..rim };
            let glass = Path::new(|b| {
                b.move_to(iced::Point::new(x, top - 3.0));
                b.line_to(iced::Point::new(x, foot + 4.0));
            });
            let round = |width: f32, tint: Color| Stroke {
                line_cap: canvas::LineCap::Round,
                ..Stroke::default().with_width(width).with_color(tint)
            };
            frame.stroke(&glass, round(9.0, rim));
            frame.fill(&Path::circle(bulb, 7.5), rim);
            frame.stroke(&glass, round(6.5, self.skin.face));
            frame.fill(&Path::circle(bulb, 6.0), self.skin.face);
            // The column, from the bulb up to the reading.
            let up = thermo_fraction(*celsius) as f32;
            let ink = heat((up * (SHADES - 1) as f32) as usize);
            let level = slot.y + thermo_level(*celsius);
            frame.fill(&Path::circle(bulb, 4.2), ink);
            frame.stroke(
                &Path::line(iced::Point::new(x, bulb.y), iced::Point::new(x, level)),
                Stroke::default().with_width(3.0).with_color(ink),
            );
            // A tick at every ten degrees, the two ends longer.
            let tens = ((THERMO_HIGH_F - THERMO_LOW_F) / 10.0).round() as usize;
            for t in 0..=tens {
                let y = foot - (foot - top) * t as f32 / tens as f32;
                let long = if t == 0 || t == tens { 6.0 } else { 3.5 };
                frame.stroke(
                    &Path::line(
                        iced::Point::new(x + 5.5, y),
                        iced::Point::new(x + 5.5 + long, y),
                    ),
                    Stroke::default().with_width(1.0).with_color(Color { a: 0.7, ..self.skin.dim }),
                );
            }
        }
    }

    /// The temperature drum: ten days, a line a day, as a drum recorder
    /// would lay them down.
    ///
    /// THE SPECTRUM DRUM'S PAPER AND THE SPECTRUM DRUM'S PEN. The ground is
    /// the same shaded one, and a line is drawn as a row of the trail is:
    /// in runs of one shade, each stroked in `heat` at the width `pen`
    /// gives, with the wider, fainter stroke under it where it is hot.
    /// What is hot here is what is out of its track: see `temp_shade`.
    ///
    /// TODAY IS AT THE FOOT AND YESTERDAY A TRACK ABOVE IT, the way the
    /// rows of the trail go up and away, and an older line is a little
    /// fainter. Every line stands on the same temperature and is drawn to
    /// the same degrees a track -- `analysis::temp_drum` -- so a day like
    /// the others stays in its own track and the lines read apart.
    ///
    /// THE LINES MAY CROSS, AND NOTHING IS HIDDEN WHERE THEY DO. A row of
    /// the trail paints the ground back under itself, because it only ever
    /// rises and what is behind it is older news. A day's temperature goes
    /// both ways from its line, and a line that has left its track for its
    /// neighbour's is the one thing this paper is kept to show.
    ///
    /// AN EMPTY DAY IS AN EMPTY TRACK: each line's baseline is ruled very
    /// faintly whether or not anything was read on it, so the paper is ten
    /// lines from the first day and fills from the foot. A stretch nothing
    /// was read in is a gap in its line. The ring is the pen, where it is
    /// now.
    fn temp_paper(&self, frame: &mut canvas::Frame, width: f32, room: (f32, f32), drum: &TempDrum) {
        let (top, paper) = (room.0 + ROW_H, room.1 - 2.0 * ROW_H);
        if paper < 8.0 || width <= TEMP_LEFT + TEMP_RIGHT + 8.0 {
            return;
        }
        frame.fill_rectangle(
            iced::Point::new(0.0, top),
            iced::Size::new(width, paper),
            shaded(self.skin.bg),
        );
        let (left, across) = (TEMP_LEFT, width - TEMP_LEFT - TEMP_RIGHT);
        // The hours: a rule down the paper at every sixth, over the
        // figures under it.
        for h in 0..=4 {
            frame.fill_rectangle(
                iced::Point::new((left + across * h as f32 / 4.0).floor(), top),
                iced::Size::new(1.0, paper),
                Color { a: 0.10, ..Color::WHITE },
            );
        }
        let area = Rectangle { x: left, y: top, width: across, height: paper };
        self.temp_lines(frame, area, drum, 1.0);
    }

    /// The drum's ten lines, in `area`: what `temp_paper` puts on its
    /// paper, and at a smaller size and with a pen `thin` of the width,
    /// what the temperature's tile is.
    fn temp_lines(&self, frame: &mut canvas::Frame, area: Rectangle, drum: &TempDrum, thin: f32) {
        use canvas::{path::Builder, Path, Stroke};
        let (left, top, across, paper) = (area.x, area.y, area.width, area.height);
        let pitch = temp_pitch(paper);
        let mut head: Option<iced::Point> = None;
        for (k, line) in drum.lines.iter().enumerate().rev() {
            let base = top + temp_line(paper, k);
            frame.fill_rectangle(
                iced::Point::new(left, base.floor()),
                iced::Size::new(across, 1.0),
                Color { a: 0.16, ..heat(0) },
            );
            let cells = line.cells.len().max(1) as f32;
            let at = |c: usize, off: f32| {
                iced::Point::new(
                    left + across * (c as f32 + 0.5) / cells,
                    (base - off * pitch).clamp(top + 1.0, top + paper - 1.0),
                )
            };
            let alpha = 1.0 - 0.45 * k as f32 / TEMP_DAYS as f32;
            let mut shades: Vec<Option<Builder>> = (0..SHADES).map(|_| None).collect();
            for c in 0..line.cells.len() {
                let Some(here) = line.cells[c] else { continue };
                if k == 0 {
                    head = Some(at(c, here));
                }
                match line.cells.get(c + 1).copied().flatten() {
                    Some(next) => {
                        let far = if here.abs() > next.abs() { here } else { next };
                        let b = shades[temp_shade(far)].get_or_insert_with(Builder::new);
                        b.move_to(at(c, here));
                        b.line_to(at(c + 1, next));
                    }
                    // A reading with nothing either side of it is a dot,
                    // or it would not be on the paper at all.
                    None if c == 0 || line.cells[c - 1].is_none() => {
                        frame.fill(
                            &Path::circle(at(c, here), 1.2 * thin),
                            Color { a: alpha, ..heat(temp_shade(here)) },
                        );
                    }
                    None => {}
                }
            }
            for (shade, b) in shades.into_iter().enumerate() {
                let Some(b) = b else { continue };
                let (path, ink, wide) = (b.build(), heat(shade), pen(shade) * thin);
                if shade > temp_shade(0.5) && thin >= 1.0 {
                    frame.stroke(
                        &path,
                        Stroke::default()
                            .with_width(wide + 3.0)
                            .with_color(Color { a: 0.22 * alpha, ..ink }),
                    );
                }
                frame.stroke(
                    &path,
                    Stroke::default().with_width(wide).with_color(Color { a: alpha, ..ink }),
                );
            }
        }
        if let Some(here) = head {
            frame.stroke(
                &Path::circle(here, 1.0 + 2.5 * thin),
                Stroke::default().with_width(1.2 * thin).with_color(Color::WHITE),
            );
        }
    }

    /// The dials, in a row from the left, as an instrument cluster.
    ///
    /// A 270-DEGREE SWEEP FROM DOWN-LEFT TO DOWN-RIGHT, which is what every
    /// speedometer and tachometer does, because it is the arc a needle can
    /// cross without the eye losing it. The bands are painted onto the face
    /// at the thresholds the rest of the program already uses, so the colour
    /// under the needle and the colour of the number above agree by
    /// construction rather than by being kept in step by hand.
    fn cluster(&self, frame: &mut canvas::Frame) {
        use iced::widget::canvas::{Path, Stroke};
        use iced::Radians;

        let start = std::f32::consts::PI * 0.75; // down-left
        let sweep = std::f32::consts::PI * 1.5; // three quarters of a turn

        for (k, face) in self.dials.iter().enumerate() {
            let (dial_r, dial_w) = (DIAL_R * self.scale, DIAL_W * self.scale);
            let cx = dial_w * (k as f32 + 0.5);
            // A FIXED HEIGHT, NOT THE MIDDLE OF THE BAND. The band grows by a
            // row for every five tubes, and a face that followed it slid down
            // away from the numerals stacked over it -- which are laid out by
            // the widget engine against the top of the panel and cannot
            // follow. Pinning the face means the digits sit in the same place
            // on it with one tube or with nine.
            let cy = DIAL_CY * self.scale;
            let c = iced::Point::new(cx, cy);

            // The face, and the bezel around it.
            frame.fill(&Path::circle(c, dial_r), self.skin.face);
            frame.stroke(
                &Path::circle(c, dial_r),
                Stroke::default().with_width(2.0).with_color(Color { a: 0.5, ..self.skin.bezel }),
            );

            // An arc of the scale, at whatever radius, in whatever colour.
            let arc_at = |frame: &mut canvas::Frame, from: f64, to: f64,
                          radius: f32, width: f32, tint: Color| {
                let a0 = start + sweep * dial_fraction(from) as f32;
                let a1 = start + sweep * dial_fraction(to) as f32;
                if a1 <= a0 + 0.004 {
                    return;
                }
                let arc = Path::new(|b| {
                    b.arc(canvas::path::Arc {
                        center: c,
                        radius: dial_r * radius,
                        start_angle: Radians(a0),
                        end_angle: Radians(a1),
                    });
                });
                frame.stroke(&arc, Stroke::default().with_width(width).with_color(tint));
            };

            // THE FIVE BANDS, PAINTED ON THE self.skin.face. Each runs from its own
            // floor to the next one's, so the colour under the needle is the
            // colour of the word for where the needle is -- attenuated,
            // nominal, advisory, warning, deadly -- and the dial agrees with
            // every number on the panel by construction.
            let bands = Band::all();
            for (i, b) in bands.iter().enumerate() {
                let to = bands.get(i + 1).map(|n| n.floor()).unwrap_or(DIAL_CEIL);
                arc_at(frame, b.floor(), to.min(DIAL_CEIL), 0.82, 5.0,
                       Color { a: 0.75, ..self.skin.face_colour(*b) });
            }

            // TICKS AT THE NUMBERS, NOT AT EQUAL ANGLES. An evenly spaced
            // ring told you where half of full scale was, which on a
            // logarithmic face is not a number anybody is looking for. These
            // are the decades -- 3, 30, 300, 3000 -- with the 2..9 of each
            // one between them, which is what every log scale ever printed
            // does and what makes the spacing legible AS logarithmic rather
            // than as a dial with uneven ticks.
            //
            // And a heavy mark at every band floor, so the place the colour
            // changes is a place the eye can find without reading the colour.
            let mut tick = |value: f64, weight: f32, alpha: f32| {
                let a = start + sweep * dial_fraction(value) as f32;
                let r1 = dial_r * if weight > 1.5 { 0.66 } else { 0.73 };
                let r2 = dial_r * 0.79;
                frame.stroke(
                    &Path::line(
                        iced::Point::new(cx + r1 * a.cos(), cy + r1 * a.sin()),
                        iced::Point::new(cx + r2 * a.cos(), cy + r2 * a.sin()),
                    ),
                    Stroke::default()
                        .with_width(weight)
                        // THE BEZEL'S COLOUR, NOT THE PAGE'S. `fg` is the
                        // colour of text on paper, and the dial face is black
                        // in BOTH skins -- so under Antiquity the ticks were
                        // dark navy on near-black and simply were not there.
                        // This is the same trap the band colours have their
                        // own `face_bands` set to avoid, and the ticks are
                        // instrument furniture like the hub and the pointer,
                        // so they take the chrome.
                        .with_color(Color { a: alpha, ..self.skin.bezel }),
                );
            };
            let mut decade = DIAL_FLOOR;
            while decade <= DIAL_CEIL * 1.0001 {
                tick(decade, 2.0, 0.75);
                for step in 2..10 {
                    let v = decade * step as f64;
                    if v < DIAL_CEIL {
                        tick(v, 1.0, 0.30);
                    }
                }
                decade *= 10.0;
            }
            for b in Band::all() {
                if b.floor() > DIAL_FLOOR && b.floor() < DIAL_CEIL {
                    tick(b.floor(), 2.0, 0.6);
                }
            }

            // THE RANGES, AS ARCS OUTSIDE THE BANDS -- the half minute and the
            // minute the needle has been bouncing between. A bug at each end,
            // coloured by the band that end is in, so an excursion into
            // warning leaves an orange mark sitting there for half a minute
            // after the needle has come back. This is a head-up display's
            // heading bug doing a VU meter's job: the arc is where it has
            // been, the needle is where it is.
            // Takes the frame rather than capturing it: `arc_at` already
            // holds a unique borrow, and two closures cannot both have one.
            let bug = |frame: &mut canvas::Frame, value: f64, radius: f32, width: f32| {
                let a = start + sweep * dial_fraction(value) as f32;
                let (r0, r1) = (dial_r * (radius - 0.05), dial_r * (radius + 0.05));
                frame.stroke(
                    &Path::line(
                        iced::Point::new(cx + r0 * a.cos(), cy + r0 * a.sin()),
                        iced::Point::new(cx + r1 * a.cos(), cy + r1 * a.sin()),
                    ),
                    Stroke::default().with_width(width).with_color(self.skin.face_colour(band(value))),
                );
            };
            for (range, radius, width, alpha) in [
                (face.range60, 0.99f32, 2.0f32, 0.30f32),
                (face.range30, 0.91f32, 3.0f32, 0.55f32),
            ] {
                let Some((lo, hi)) = range else { continue };
                arc_at(frame, lo, hi, radius, width, Color { a: alpha, ..self.skin.hud });
                bug(frame, lo, radius, width + 0.5);
                bug(frame, hi, radius, width + 0.5);
            }

            // THE SLOW POINTER: the half minute, under the needle.
            //
            // A DIAL CAN SHOW TWO TIME CONSTANTS AT ONCE AND A NUMBER CANNOT,
            // which is most of the argument for drawing a dial at all. The
            // needle is three seconds and moves; this is thirty and barely
            // does, so the gap between them IS the trend -- needle above
            // pointer is a rising room, and the two together are the reading
            // and its context in one glance.
            //
            // DRAWN AS A REFERENCE AND NOT AS A SECOND NEEDLE: no
            // counterweight, chrome rather than a band colour, and stopping
            // short of the hub. It must never be mistaken for the reading.
            if let Some(v) = face.pointer {
                let a = start + sweep * dial_fraction(v) as f32;
                let (r0, r1) = (dial_r * 0.30, dial_r * 0.795);
                let (ca, sa) = (a.cos(), a.sin());
                frame.stroke(
                    &Path::line(
                        iced::Point::new(cx + r0 * ca, cy + r0 * sa),
                        iced::Point::new(cx + r1 * ca, cy + r1 * sa),
                    ),
                    Stroke::default()
                        .with_width(1.4)
                        .with_color(Color { a: 0.85, ..self.skin.bezel }),
                );
                // A diamond at the tip, so which end is pointing is not a
                // question the eye has to work out from the hub.
                let (px, py) = (-sa, ca);
                let mid = dial_r * 0.70;
                let w = 2.6f32;
                let kite = Path::new(|b| {
                    b.move_to(iced::Point::new(cx + r1 * ca, cy + r1 * sa));
                    b.line_to(iced::Point::new(cx + mid * ca + px * w, cy + mid * sa + py * w));
                    b.line_to(iced::Point::new(
                        cx + (mid - dial_r * 0.08) * ca,
                        cy + (mid - dial_r * 0.08) * sa,
                    ));
                    b.line_to(iced::Point::new(cx + mid * ca - px * w, cy + mid * sa - py * w));
                    b.close();
                });
                frame.fill(&kite, Color { a: 0.9, ..self.skin.bezel });
            }

            // A NEEDLE PER TUBE ON THIS FACE, each in its own colour and each
            // a little shorter than the one before, so two tubes reading the
            // same number are two needles that can still be told apart
            // instead of one that has swallowed the other.
            let n = face.needles.len().max(1);
            for (j, (tube, value)) in face.needles.iter().enumerate() {
                let Some(v) = value else { continue };
                let a = start + sweep * dial_fraction(*v) as f32;
                let reach = dial_r * (0.74 - 0.05 * (j as f32).min(4.0));
                let (ca, sa) = (a.cos(), a.sin());
                let tint = if *tube == usize::MAX {
                    self.skin.face_colour(band(*v))
                } else {
                    self.skin.face_tube(*tube)
                };
                // A counterweight the other side of the hub, as a real needle
                // has: it is what stops the dial looking like a clock hand.
                let back = dial_r * 0.17;
                if face.weight <= 0.0 {
                    frame.stroke(
                        &Path::line(
                            iced::Point::new(cx - back * ca, cy - back * sa),
                            iced::Point::new(cx + reach * ca, cy + reach * sa),
                        ),
                        Stroke::default()
                            .with_width(if n > 3 { 1.8 } else { 2.5 })
                            .with_color(tint),
                    );
                    continue;
                }
                // THE HEAVY KIND: a filled taper rather than a stroke, which
                // is the only way to be wide at the hub and sharp at the tip.
                // A stroke of this width would be a rectangle with a blunt
                // end, and a blunt end on a dial is a reading you cannot take
                // to better than a couple of degrees.
                let (px, py) = (-sa, ca);
                let half = face.weight;
                let tail = half * 0.55;
                let needle = Path::new(|b| {
                    b.move_to(iced::Point::new(cx + reach * ca, cy + reach * sa));
                    b.line_to(iced::Point::new(cx + px * half, cy + py * half));
                    b.line_to(iced::Point::new(
                        cx - back * ca + px * tail,
                        cy - back * sa + py * tail,
                    ));
                    b.line_to(iced::Point::new(
                        cx - back * ca - px * tail,
                        cy - back * sa - py * tail,
                    ));
                    b.line_to(iced::Point::new(cx - px * half, cy - py * half));
                    b.close();
                });
                frame.fill(&needle, tint);
            }
            // The hub last, over every needle's root, as a real one is.
            frame.fill(&Path::circle(c, 5.0), self.skin.bezel);
            frame.fill(&Path::circle(c, 2.4), Color { a: 0.9, ..self.skin.face });
        }
    }

    fn cascade(&self, frame: &mut canvas::Frame, bounds: Rectangle, room: (f32, f32)) {
        let total: usize = self.strip.iter().map(|t| t.columns).sum();
        if total == 0 {
            return;
        }
        let bar = bounds.width / total as f32;
        // THE HELD SCALE, not the tallest bar in view. Taking the maximum
        // afresh each frame made the strip breathe -- every burst rescaled it
        // and every quiet second rescaled it back, so nothing on it stood
        // still long enough to be read. The window holds the top by the rule
        // somebody chose with `s`, and a bar's height is its value by the
        // mapping chosen with `l`: see `Scale`, `lift`.
        let sc = self.strip_scale;
        let top_v = sc.top.max(1e-9);
        let lifted = |v: f64| lift(v, top_v, sc.mapping, self.knee) as f32;
        let tick = 3.0f32;
        // WHATEVER IS LEFT, SPLIT THREE TO TWO. The panel grows with the
        // window rather than leaving a band of empty grey under the table,
        // and the cascade gets the larger share because it is the one people
        // watch second by second. See `regions`, which does the splitting.
        let top = room.0;
        let height = (room.1 - tick).max(1.0);
        let floor = top + tick + height;
        let mut x0 = 0.0f32;

        // THE TICKS UP THE STRIP, faint, under the bars: where the words at
        // its right edge are. On a symlog strip they are the dial's marks,
        // and they are what makes its heights readable at all -- the same
        // gap between two ticks is a different number of counts every time.
        for v in strip_ticks(top_v, sc.mapping, self.knee) {
            frame.fill_rectangle(
                iced::Point::new(0.0, floor - lifted(v) * height),
                iced::Size::new(bounds.width, 1.0),
                Color { a: 0.16, ..self.skin.dim },
            );
        }

        for (ti, tier) in self.strip.iter().enumerate() {
            let w = tier.columns as f32 * bar;
            // A tier's own patch of background, a shade apart from its
            // neighbours, so the hand-over from one resolution to the next is
            // visible rather than something you have to be told about.
            let interleave = ti + 1 == self.strip.len() && self.tubes > 1;
            if ti % 2 == 1 || interleave {
                frame.fill_rectangle(
                    iced::Point::new(x0, top + tick),
                    iced::Size::new(w, height),
                    self.skin.tier_wash(),
                );
            }
            // AND A LINE AT THE ONE BOUNDARY THAT IS NOT A DOUBLING. Every
            // hand-over to the left of it is the same measurement over twice
            // as long; this one is where the strip stops measuring TIME and
            // starts measuring ARRIVAL -- a bar to the right of it is one
            // tube's one-second reading placed where it landed, and 1/n is
            // its spacing and not its window. The alternating wash says
            // "another tier" and cannot say that.
            //
            // It is a narrow tier now that it is capped to four seconds of
            // the rota, so the line also stops it reading as a stray gap at
            // the edge of the strip.
            if interleave {
                frame.fill_rectangle(
                    iced::Point::new(x0 - 1.0, top + tick),
                    iced::Size::new(1.0, height),
                    Color { a: 0.45, ..self.skin.hud },
                );
            }
            // THE FINEST TIER IS THE ONE THAT KNOWS WHO SAID WHAT. Every bar
            // in it is one tube's reading, so with a pair it is drawn in that
            // tube's colour and the two interleave visibly -- which is the
            // only place the extra time resolution can be SEEN. Every tier
            // left of it is a mean over both and takes the level colours,
            // because from there on the two have merged into one number.
            let finest = ti + 1 == self.strip.len() && self.tubes > 1;
            for (i, v) in tier.values.iter().enumerate() {
                let Some(v) = v else { continue };
                if *v <= 0.0 {
                    continue;
                }
                let over = clipped(*v, top_v);
                let h = lifted(*v) * height;
                let tint = if finest {
                    // The sources run to the newest sample, as the tier does.
                    let back = tier.columns - i;
                    match self.sources.len().checked_sub(back).and_then(|j| self.sources.get(j)) {
                        Some(t) => self.skin.tube(*t as usize),
                        None => self.skin.dim,
                    }
                } else {
                    // Coloured by the rate a whole minute at that height
                    // would be, so the strip and the number above it agree
                    // about what "raised" means.
                    self.skin.colour(band(*v * 60.0))
                };
                frame.fill_rectangle(
                    iced::Point::new(x0 + i as f32 * bar, top + tick + height - h),
                    iced::Size::new((bar - 0.6).max(1.0), h),
                    tint,
                );
                // A BAR OVER THE TOP IS SAID TO BE, and not drawn as if the
                // top were its height. A caret on it, in the warning colour,
                // as wide as the bar or six pixels if the bar is narrower:
                // the strip is full height there because the bar went
                // further, and its value is in the words over it.
                if over {
                    let cx = x0 + (i as f32 + 0.5) * bar;
                    let half = (bar * 0.5).max(3.0);
                    let caret = canvas::Path::new(|b| {
                        b.move_to(iced::Point::new(cx, top + tick));
                        b.line_to(iced::Point::new(cx + half, top + tick + 6.0));
                        b.line_to(iced::Point::new(cx - half, top + tick + 6.0));
                        b.close();
                    });
                    frame.fill(&caret, self.skin.warn);
                }
            }
            // Over the fine tier, a tick where each log row closes: the frames
            // the log is cut into, scrolling left with the counts.
            if (tier.seconds - 1.0).abs() < 1e-9 && self.every > 0 {
                for j in 0..tier.columns {
                    let a = self.n - tier.columns as i64 + j as i64;
                    if a > 0 && a % self.every == 0 {
                        frame.fill_rectangle(
                            iced::Point::new(x0 + j as f32 * bar, top),
                            iced::Size::new(1.0, tick),
                            self.skin.dim,
                        );
                    }
                }
            }
            x0 += w;
        }

        // THE TREND, OVER THE BARS IT IS THE MEAN OF. A line from the middle
        // of each bar's top to the next, at the height of that bar taken
        // with its neighbours -- see analysis::trend. One line across every
        // tier, because the strip is one stretch of time; broken where
        // nothing was measured, and not drawn over the interleave, whose
        // bars are not a rate over time.
        //
        // DRAWN LAST AND IN THE COLOUR OF THE TEXT, which no bar has: the
        // bars take the level colours and the tubes', and a line in any of
        // those -- or in the readout's teal, which was tried -- is lost in
        // the green it spends most of its time crossing. Under it a wider
        // one in the panel's ground, so it can be followed across a bar.
        let mut x0 = 0.0f32;
        let mut runs: Vec<Vec<iced::Point>> = vec![Vec::new()];
        for (tier, line) in self.strip.iter().zip(analysis::trend(&self.strip)) {
            for (i, v) in line.iter().enumerate() {
                match v {
                    Some(v) => {
                        let h = lifted(*v) * height;
                        runs.last_mut().unwrap().push(iced::Point::new(
                            x0 + (i as f32 + 0.5) * bar,
                            top + tick + height - h,
                        ));
                    }
                    None if !runs.last().unwrap().is_empty() => runs.push(Vec::new()),
                    None => {}
                }
            }
            x0 += tier.columns as f32 * bar;
        }
        for run in runs.iter().filter(|r| r.len() > 1) {
            let path = canvas::Path::new(|b| {
                b.move_to(run[0]);
                for p in &run[1..] {
                    b.line_to(*p);
                }
            });
            frame.stroke(
                &path,
                canvas::Stroke::default()
                    .with_width(3.0)
                    .with_color(Color { a: 0.55, ..self.skin.bg }),
            );
            frame.stroke(
                &path,
                canvas::Stroke::default()
                    .with_width(1.3)
                    .with_color(Color { a: 0.9, ..self.skin.fg }),
            );
        }

        // A SCALE ON ITS WAY DOWN IS SAID TO BE. While a held top is still
        // sinking toward where the bars would put it, a dashed line runs
        // along it, and the words in the corner say "settling": so a strip
        // whose bars grow while the room stays the same is not read as a
        // room getting louder. Gone the moment the top has arrived.
        if sc.settling() {
            let mut x = 0.0f32;
            while x < bounds.width {
                frame.fill_rectangle(
                    iced::Point::new(x, top + tick),
                    iced::Size::new(4.0f32.min(bounds.width - x), 1.0),
                    Color { a: 0.55, ..self.skin.dim },
                );
                x += 8.0;
            }
        }

        // WHERE THE POINTER IS, ON THE LINE. A circle on the trend at the
        // bar the pointer is over -- or on the bar's own top, over the
        // interleave, which has no trend -- and a hair down to the floor,
        // so which bar it is can be seen. The words are the window's.
        let Some(p) = self.hover.filter(|p| p.y >= top && p.y <= top + tick + height) else {
            return;
        };
        let Some((k, i)) = bar_at(&self.strip, p.x, bounds.width) else { return };
        let value = analysis::trend(&self.strip)
            .get(k)
            .and_then(|l| l.get(i).copied().flatten())
            .or_else(|| self.strip[k].values.get(i).copied().flatten());
        let Some(value) = value else { return };
        let before: usize = self.strip[..k].iter().map(|t| t.columns).sum();
        let x = (before + i) as f32 * bar + bar / 2.0;
        let y = top + tick + height - lifted(value) * height;
        frame.fill_rectangle(
            iced::Point::new(x, y),
            iced::Size::new(1.0, top + tick + height - y),
            Color { a: 0.35, ..self.skin.fg },
        );
        let at = iced::Point::new(x, y);
        frame.fill(&canvas::Path::circle(at, 4.5), self.skin.bg);
        frame.stroke(
            &canvas::Path::circle(at, 4.5),
            canvas::Stroke::default().with_width(1.6).with_color(self.skin.fg),
        );
        frame.fill(&canvas::Path::circle(at, 1.6), self.skin.warn);
    }

    /// The trail: a spectrum every ten seconds, as a line, one under
    /// another, the way a drum recorder lays an earthquake down.
    ///
    /// IT IS THE SPECTRUM, GOING UP THE PAPER AND AWAY. The newest row is
    /// drawn on the line the spectrum's bars stand on, the foot of the
    /// ground, next to the counts it was made from; every older one is four
    /// pixels further up. A row arrives at the foot and the rest move up to
    /// let it in, a tenth of a row each second. There is no box, no second
    /// axis and no words: the axis is the spectrum's, under the ground, and
    /// a period is where it is in both -- `axis`.
    ///
    /// IT CAME DOWN THE PAPER FOR AN AFTERNOON, newest at the head, and the
    /// row that mattered most was the one furthest from the counts and
    /// behind every other.
    ///
    /// UP IS MORE. A trace rises from its line for what is louder, as a
    /// bar of the spectrum does and as every other chart on the panel
    /// does. It hung for an afternoon, under a spectrum that hung, and a
    /// peak that points at the floor is read as a dip.
    ///
    /// THE GROUND IS SHADED, half way to black, so that a bright line is
    /// bright against something. On paper the pen could only be darker than
    /// its ground, and the loudest thing on it was the least like light.
    ///
    /// THE PEN IS A HOT ONE, and says how loud in three ways at once. Its
    /// COLOUR is a temperature: `heat`. Its WIDTH grows with the same
    /// figure, from under a pixel to three. And over the line luck reaches
    /// it has a GLOW, a wider stroke of the same colour under it. How loud
    /// is against the luck line and not against the loudest in view, so a
    /// colour and a width mean the same on every paper.
    ///
    /// THE WHOLE TRACE IS AS BRIGHT AS THE ROOM COUNTED. A row has a level
    /// -- what was counted in its own five minutes, against the long
    /// average -- and that is the trace's opacity: a row from a room
    /// counting twice its usual is the brightest there is, and one from a
    /// room at half is a ghost. So the paper says when the rate rose as
    /// well as what it rose at.
    ///
    /// A PEAK IS MARKED, where a row stands over both its neighbours and
    /// over the luck line: a dot, in the pen's colour. And THE ONE LOUDEST
    /// THING ON THE PAPER has a ring, which is the only white on it.
    ///
    /// HOW FAR IT RISES is `analysis::gain`. AND THE ROW IN FRONT HIDES
    /// WHAT IS BEHIND IT, where in front is newer and further down: a
    /// trace rises over the lines above its own, so under each trace the
    /// ground is painted back in, oldest row first and newest last, and
    /// the lines do not run through each other. That is all the depth
    /// there is.
    fn trail(&self, frame: &mut canvas::Frame, width: f32, room: (f32, f32)) {
        use canvas::{path::Builder, Path, Stroke};
        let (top, height) = room;
        let ground = shaded(self.skin.bg);
        frame.fill_rectangle(
            iced::Point::new(0.0, top),
            iced::Size::new(width, height),
            ground,
        );
        let Some(x_of) = self.axis(width) else { return };
        let luck = self.fall_luck;
        // THE PAPER DOES NOT CREEP. It used to slide up a little every second
        // on its way to the next row, so the whole stack was always in
        // motion; sped up in a recording that read as flames, and at rest it
        // smeared the one thing a drum recorder does cleanly. A recorder
        // writes a line, and the line stays where it was written until the
        // next one is laid down beside it. So the rows stand still for the
        // eight seconds a row takes, and step once when the new one arrives.
        let _ = self.fall_age;
        let slide = 0.0f32;
        // The foot of the ground: the line the spectrum stands on, which
        // is the newest row's.
        let base = top + height;
        let shown = ((height / TRAIL_STEP) as usize + 1).min(self.fall.len());
        // The loudest thing on the paper rises the whole reach, and never
        // less than luck does: see `analysis::gain`. And the row that
        // counted most is as bright as ink is, and never for less than
        // twice the usual.
        let on_axis = |row: &analysis::TrailRow| -> Vec<(usize, f32)> {
            row.bins
                .iter()
                .enumerate()
                .filter_map(|(i, (period, _))| Some((i, x_of(*period as f64)?)))
                .collect()
        };
        let rows: Vec<(usize, &analysis::TrailRow, Vec<(usize, f32)>)> = self
            .fall
            .iter()
            .enumerate()
            .take(shown)
            .map(|(k, row)| (k, row, on_axis(row)))
            .filter(|(_, _, across)| across.len() >= 2)
            .collect();
        let loudest = self.loudest(&x_of);
        let busiest = rows.iter().map(|(_, row, _)| row.level).fold(2.0f32, f32::max) as f64;
        let mut extreme: Option<(f32, iced::Point)> = None;

        for (k, row, across) in rows.iter().rev() {
            let line = base - (*k as f32 + slide) * TRAIL_STEP;
            if line < top {
                continue;
            }
            let power = |i: usize| row.bins[i].1;
            let at = |i: usize| {
                (line - analysis::gain(power(i) as f64, loudest) as f32 * TRAIL_REACH).max(top)
            };
            // The ground, put back under the trace.
            let mut under = Builder::new();
            under.move_to(iced::Point::new(across[0].1, line));
            for (i, x) in across {
                under.line_to(iced::Point::new(*x, at(*i)));
            }
            under.line_to(iced::Point::new(across[across.len() - 1].1, line));
            under.close();
            frame.fill(&under.build(), ground);

            // As bright as the room counted, and a little fainter for
            // being older: further up the paper is further away.
            let bright = 0.30 + 0.70 * analysis::gain(row.level as f64, busiest) as f32;
            let away = (*k as f32 + slide) / FALL_DEPTH as f32;
            let alpha = bright * (1.0 - 0.35 * away.clamp(0.0, 1.0));
            let mut shades: Vec<Option<Builder>> = (0..SHADES).map(|_| None).collect();
            for pair in across.windows(2) {
                let ((i, x0), (j, x1)) = (pair[0], pair[1]);
                let b = shades[shade_of(power(i).max(power(j)), luck)]
                    .get_or_insert_with(Builder::new);
                b.move_to(iced::Point::new(x0, at(i)));
                b.line_to(iced::Point::new(x1, at(j)));
            }
            for (shade, b) in shades.into_iter().enumerate() {
                let Some(b) = b else { continue };
                let (path, ink, wide) = (b.build(), heat(shade), pen(shade));
                if shade >= shade_of(luck, luck) {
                    frame.stroke(
                        &path,
                        Stroke::default()
                            .with_width(wide + 3.0)
                            .with_color(Color { a: 0.22 * alpha, ..ink }),
                    );
                }
                frame.stroke(
                    &path,
                    Stroke::default().with_width(wide).with_color(Color { a: alpha, ..ink }),
                );
            }
            for i in row.peaks(luck) {
                let Some((_, x)) = across.iter().find(|(j, _)| *j == i) else { continue };
                let here = iced::Point::new(*x, at(i));
                frame.fill(
                    &Path::circle(here, 2.2),
                    Color { a: alpha.max(0.6), ..heat(shade_of(power(i), luck)) },
                );
                if extreme.map_or(true, |(p, _)| power(i) > p) {
                    extreme = Some((power(i), here));
                }
            }
        }
        if let Some((_, here)) = extreme {
            frame.stroke(
                &Path::circle(here, 5.0),
                Stroke::default().with_width(1.4).with_color(Color::WHITE),
            );
        }
    }

    /// The top of the paper's scale: the loudest thing on it, and never
    /// less than luck reaches. THE SPECTRUM IS DRAWN TO IT TOO, so that a
    /// peak in the spectrum stands as high as the same peak in a row.
    ///
    /// UNLESS THE INK IS CAPPED, with `i`: then no higher than four times
    /// what luck reaches, so one loud row does not fade the rest. See
    /// `drum::capped`. The spectrum in front is drawn to the same top either
    /// way, so the front row and the rows over it still agree.
    fn loudest(&self, x_of: &impl Fn(f64) -> Option<f32>) -> f64 {
        let shown = self.fall.len().min(FALL_DEPTH);
        let loudest = self
            .fall
            .iter()
            .take(shown)
            .flat_map(|row| row.bins.iter())
            .filter(|(period, _)| x_of(*period as f64).is_some())
            .map(|(_, power)| *power)
            .fold(self.fall_luck, f32::max) as f64;
        match self.strip_scale.ink {
            Ink::Loudest => loudest,
            Ink::Capped => radbeeper::drum::capped(loudest, self.fall_luck),
        }
    }

    /// Where a period is across the panel, for the spectrum and for the
    /// trail under it: the one arithmetic both are drawn by, which is
    /// `stretches` and `place`. None where nothing has answered yet; and,
    /// of a period, None where it is off the axis.
    fn axis(&self, width: f32) -> Option<impl Fn(f64) -> Option<f32>> {
        if self.layers.iter().all(|l| l.rel.is_empty()) {
            return None;
        }
        let (shortest, longest) = ladder_ends(&self.layers);
        let axis = stretches(period_floor(shortest, longest), longest);
        // LONG PERIODS ON THE LEFT, as the terminal monitor has always drawn
        // them and as the captions under this panel say. It ran the other way
        // for exactly as long as it took somebody to read the axis.
        Some(move |period: f64| place(&axis, period).map(|x| x * width))
    }

    /// The overlay: three spectra on one logarithmic period axis.
    ///
    /// LOG PERIOD, NOT BIN INDEX. Three windows have three different bin
    /// spacings and three different longest periods, so plotting them by bin
    /// would put the same physical period in three different places and the
    /// overlay would say nothing. On a log-period axis a real line stands at
    /// the same x in every layer that can see it, and the layers that cannot
    /// simply stop short -- which is itself the useful picture, because a
    /// period only one long window reaches is exactly the one worth doubting.
    ///
    /// TRANSPARENT AND ADDITIVE-LOOKING ON PURPOSE. Each layer is drawn at a
    /// third alpha in one primary, so two layers agreeing read as a blend and
    /// a lone spike keeps its own colour and announces which window it came
    /// from.
    ///
    /// STANDING, bars upward, as it first was. It hung from the floor of the
    /// counts for an afternoon, to close the band of nothing between the
    /// two charts, and a peak that points at the floor was read as a dip.
    /// Up is more on every chart of the panel. The bars stand on the foot
    /// of the ground, over the counts; with the trail, that is the line
    /// the newest row is drawn on.
    ///
    /// ON THE SHADED GROUND IT IS THE FRONT ROW OF THE DRUM: `lit`. One
    /// trace joined from the windows as a row is, on the rows' scale, in
    /// the rows' pen. On paper, without the drum, it is the three windows
    /// as bars in their own inks, as it always was.
    fn spectrum(&self, frame: &mut canvas::Frame, bounds: Rectangle, room: (f32, f32), lit: bool) {
        // UP IS MORE: the bars stand on the foot of their room.
        let (top, h) = room;
        let floor = top + h;
        let live: Vec<&Layer> = self.layers.iter().filter(|l| !l.rel.is_empty()).collect();
        let Some(x_of) = self.axis(bounds.width) else { return };
        let (shortest, longest) = ladder_ends(&self.layers);
        // ONE SCALE FOR EVERY LAYER, so the taller of two peaks is the
        // louder. ON THE GROUND IT IS THE ROWS' SCALE: the same top and the
        // same reach, from the same line, so that the spectrum's peak at a
        // period stands exactly under the rows' ridge at it. On paper it is
        // the room's own: the loudest bar in view, and never under a little
        // more than luck reaches, so a flat spectrum does not fill the
        // panel with its own noise. The heights are `analysis::gain`.
        let (peak, reach) = if lit {
            (self.loudest(&x_of), TRAIL_REACH)
        } else {
            let peak = live
                .iter()
                .flat_map(|l| {
                    let floor = layer_floor(l.window, shortest, longest);
                    l.rel
                        .iter()
                        .enumerate()
                        .filter(move |(i, _)| l.window as f64 / (*i + 1) as f64 >= floor)
                        .map(|(_, v)| *v)
                })
                .fold(0.0f64, f64::max)
                .max(live.iter().map(|l| l.luck).fold(0.0, f64::max) * 1.6)
                .max(1e-9);
            (peak, h)
        };

        // The luck line of the tightest layer: the height a peak has to clear
        // before it means anything at all.
        let luck = live.iter().map(|l| l.luck).fold(f64::INFINITY, f64::min);
        if luck.is_finite() {
            frame.fill_rectangle(
                iced::Point::new(0.0, floor - analysis::gain(luck, peak) as f32 * reach),
                iced::Size::new(bounds.width, 1.0),
                if lit { Color { a: 0.55, ..Color::WHITE } } else { Color { a: 0.30, ..self.skin.dim } },
            );
        }

        if lit {
            // THE SPECTRUM AS THE FRONT ROW OF THE DRUM. One trace, joined
            // from the windows exactly as a row is -- every bin of the
            // shortest, and of each longer one only the bins beyond the
            // window before -- a point for each bin at the place `axis`
            // gives its period and the height `gain` gives its power
            // against the paper's own top, from the line the newest row
            // is on; and drawn by the same pen, `heat` and `pen` keyed to
            // the same luck line, so the same power is the same colour and
            // the same width here as in any row. Nothing is folded to a
            // pixel and nothing is offset by half of one: a peak here and
            // the same peak in the row above are the same pixel across.
            //
            // What it gives up is the three inks, and with them the extra
            // bins the longer windows have inside the shorter one's range.
            // Those were three lines in colours nobody could match to the
            // rows, and the rows are what this is for.
            use canvas::{path::Builder, Stroke};
            let mut sorted: Vec<&Layer> = live.clone();
            sorted.sort_by_key(|l| l.window);
            let mut points: Vec<(f32, f32)> = Vec::new();
            let mut before = 0usize;
            for l in &sorted {
                let shortest_drawn = layer_floor(l.window, shortest, longest);
                for (i, v) in l.rel.iter().enumerate() {
                    let period = l.window as f64 / (i + 1) as f64;
                    if period < shortest_drawn || (before > 0 && period <= before as f64) {
                        continue;
                    }
                    if let Some(x) = x_of(period) {
                        points.push((x, *v as f32));
                    }
                }
                before = l.window;
            }
            points.sort_by(|a, b| a.0.total_cmp(&b.0));
            let at = |v: f32| floor - analysis::gain(v as f64, peak) as f32 * reach;
            let luck = self.fall_luck;
            let mut shades: Vec<Option<Builder>> = (0..SHADES).map(|_| None).collect();
            for pair in points.windows(2) {
                let ((x0, v0), (x1, v1)) = (pair[0], pair[1]);
                let b = shades[shade_of(v0.max(v1), luck)].get_or_insert_with(Builder::new);
                b.move_to(iced::Point::new(x0, at(v0)));
                b.line_to(iced::Point::new(x1, at(v1)));
            }
            for (shade, b) in shades.into_iter().enumerate() {
                let Some(b) = b else { continue };
                let (path, ink, wide) = (b.build(), heat(shade), pen(shade));
                if shade >= shade_of(luck, luck) {
                    frame.stroke(
                        &path,
                        Stroke::default().with_width(wide + 3.0).with_color(Color { a: 0.22, ..ink }),
                    );
                }
                frame.stroke(&path, Stroke::default().with_width(wide).with_color(ink));
            }
            return;
        }

        for l in &live {
            let idx = self
                .layers
                .iter()
                .position(|x| x.window == l.window)
                .unwrap_or(0);
            let tint = self.skin.layers[idx.min(self.skin.layers.len() - 1)];
            let (ink, wide) = (Color { a: self.skin.layer_alpha, ..tint }, 1.0);
            // Bins are dense at the short-period end of a log axis, so fold
            // them onto columns and keep the LOUDEST in each: a single sharp
            // line is what is being looked for, and averaging it with its
            // quiet neighbours is how it disappears.
            // ONLY THE BAND THIS WINDOW CAN RESOLVE. Below its floor the
            // bins are closer together than a bar is wide, and folding them
            // would draw the largest of a crowd rather than a line.
            let shortest_drawn = layer_floor(l.window, shortest, longest);
            let mut col: Vec<f64> = vec![0.0; bounds.width.max(1.0) as usize];
            for (i, v) in l.rel.iter().enumerate() {
                let period = l.window as f64 / (i + 1) as f64;
                if period < shortest_drawn {
                    continue;
                }
                let Some(x) = x_of(period) else { continue };
                let x = x as usize;
                if x < col.len() && *v > col[x] {
                    col[x] = *v;
                }
            }
            for (x, v) in col.iter().enumerate() {
                if *v <= 0.0 {
                    continue;
                }
                let bh = analysis::gain(*v, peak) as f32 * h;
                frame.fill_rectangle(
                    iced::Point::new(x as f32, floor - bh),
                    iced::Size::new(wide, bh),
                    ink,
                );
            }
        }
    }
}

// -------------------------------------------------------------------- shot ---

/// How long `--shot` waits before the picture, unless told: long enough for
/// a service's history to have arrived and the first snapshots to be drawn.
const SHOT_AFTER: f64 = 20.0;

/// One `Shoot`, when `--shot-after` has passed.
///
/// A THREAD THAT SLEEPS, for the reason the feed is one: this crate carries
/// no timer backend. See `App::subscription`.
fn shoot_when_due() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(1, async |mut out| {
        std::thread::spawn(move || {
            let wait = SHOT.get().map(|s| s.1).unwrap_or(SHOT_AFTER);
            std::thread::sleep(Duration::from_secs_f64(wait));
            // The channel is one deep and the interface may be busy: asked
            // until it is taken.
            while out.try_send(Message::Shoot).is_err() {
                std::thread::sleep(Duration::from_millis(50));
            }
        });
    })
}

/// A picture as a PNG file: eight bits each of red, green, blue and alpha.
///
/// WRITTEN OUT BY HAND, AND NOT COMPRESSED. This crate depends on iced and
/// on radbeeper and on nothing else, and a picture of the window is not
/// worth a third. A PNG's pixels are a zlib stream, and zlib allows a block
/// that is stored as it stands, so the file is the pixels with a header and
/// three checksums: larger than a compressed one by several times, and read
/// by everything that reads a PNG.
fn png_of(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let row = width as usize * 4;
    // Every row begins with the byte that says it is not filtered.
    let mut raw = Vec::with_capacity((row + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0);
        let line = rgba.get(y * row..(y + 1) * row).unwrap_or(&[]);
        raw.extend_from_slice(line);
        // A picture shorter than it says it is, is black where it ends.
        raw.resize((y + 1) * (row + 1), 0);
    }
    // The zlib stream: its two-byte head, stored blocks of at most 65535
    // bytes each with its length and the length's complement, and the
    // Adler-32 of what was stored.
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65535).peekable();
    if blocks.peek().is_none() {
        z.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(block) = blocks.next() {
        z.push(blocks.peek().is_none() as u8);
        z.extend_from_slice(&(block.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        z.extend_from_slice(block);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut chunk = |name: &[u8; 4], body: &[u8]| {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        let from = out.len();
        out.extend_from_slice(name);
        out.extend_from_slice(body);
        let sum = crc32(&out[from..]);
        out.extend_from_slice(&sum.to_be_bytes());
    };
    let mut head = Vec::with_capacity(13);
    head.extend_from_slice(&width.to_be_bytes());
    head.extend_from_slice(&height.to_be_bytes());
    // Eight bits a channel, colour with alpha, and the only compression,
    // filter and interlace a PNG has.
    head.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &head);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

/// The CRC a PNG chunk ends with: the one zlib and Ethernet use.
fn crc32(bytes: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (n, slot) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    !bytes.iter().fold(!0u32, |c, b| table[((c ^ *b as u32) & 0xff) as usize] ^ (c >> 8))
}

/// The checksum a zlib stream ends with.
fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    // 5552 bytes is as many as can be added before either sum can pass 32
    // bits, so the remainder is taken once a run and not once a byte.
    for run in bytes.chunks(5552) {
        for byte in run {
            a += *byte as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

// -------------------------------------------------------------------- feed ---

/// The mean rate across the tubes, from windows holding every tube's samples.
///
/// OVER THE TUBE-SECONDS THAT WERE MEASURED, not over the tubes plugged in:
/// a tube that has stopped answering is not in the division. See
/// `Windows::mean`, and `mean_cpm` in the monitor, which is the same rule.
fn mean_of(w: &Windows, span: f64, tubes: usize) -> Option<f64> {
    if tubes <= 1 { w.average(span) } else { w.mean(span) }
}

/// One sigma on that mean, in CPM.
///
/// Arrivals are Poisson, so the whole of the uncertainty is the count behind
/// the number: N arrivals give a relative error of 1/sqrt(N), and the counts
/// behind a mean of `tubes` tubes over `span` seconds is `cpm * span * tubes /
/// 60`. THIS is what a second counter buys -- the same figure, known to within
/// a factor of root two better -- and printing it is the only way the benefit
/// is visible at all.
///
/// THE COUNTS THE WINDOW HOLDS, which is that product only while every tube
/// answers every second. See `Windows::sigma`.
fn sigma_of(w: &Windows, span: f64, tubes: usize) -> Option<f64> {
    if tubes > 1 {
        return w.sigma(span);
    }
    let cpm = w.average(span)?;
    let n = cpm * span / 60.0;
    (n > 0.0).then(|| cpm / n.sqrt())
}

/// The stream of snapshots, and the thread that makes them.
///
/// RECONNECTING IS THE NORMAL CASE, not an error path. The service is
/// restarted when the machine is, when a counter is unplugged, and whenever
/// somebody upgrades it; a window left open across any of those should pick
/// the counters back up by itself rather than have to be closed and reopened.
fn feed() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(32, async |mut out| {
        std::thread::spawn(move || {
            let dir = logs_dir();
            // THE LONG PAPERS ARE READ ON A THREAD OF THEIR OWN. A month of
            // days with no finished lines kept is a second of reading and
            // transforming, a year of months more, and this thread has a
            // needle to move twelve times a second. They are read at the
            // start and every few minutes after, whether or not anything
            // is serving: they are made from the log, not the stream.
            let (long_out, long_in) = std::sync::mpsc::channel();
            {
                let dir = dir.clone();
                std::thread::spawn(move || loop {
                    let now = clock::now();
                    let both = (
                        longdrum::rows(&dir, Paper::Day, now, DAY_LINES),
                        longdrum::rows(&dir, Paper::Month, now, MONTH_LINES),
                    );
                    if long_out.send(both).is_err() {
                        break;
                    }
                    std::thread::sleep(LOG_REREAD);
                });
            }
            let mut days: Arc<Vec<Option<LongRow>>> = Arc::new(Vec::new());
            let mut months: Arc<Vec<Option<LongRow>>> = Arc::new(Vec::new());
            let mut long_made = 0u64;
            loop {
                let Some(mut client) = Client::attach(&dir) else {
                    let _ = out.try_send(Message::Adrift(format!(
                        "nothing is serving {}",
                        broker::socket_path(&dir).display()
                    )));
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                };
                // BOTH CHANGE WHILE THE WINDOW IS OPEN. A counter plugged
                // into the running service arrives as an event, not a
                // reconnection, so everything sized by the tube count has to
                // be able to grow: the windows, the pools, the colours, the
                // divisor under every combined figure and the unit of the
                // cascade's finest tier.
                let mut id = client.identity().clone();
                let mut tubes = id.len().max(1);
                let mut present: Vec<bool> = vec![true; tubes];
                // One set of windows per tube, and one across all of them.
                let mut each: Vec<Windows> =
                    (0..tubes).map(|_| Windows::new(&id.spans)).collect();
                let mut all = Windows::new(&id.spans);
                let mut ladder: Vec<Spectrum> =
                    LADDER.iter().map(|w| Spectrum::new(*w)).collect();
                // The same seconds, a row at a time. The rows are shared
                // with the interface and made again only when one arrives.
                // The shortest window and the spectrum's own three, so a
                // row reaches as far left as the axis does: see `Trail`.
                let mut fall = Trail::new(
                    &[FALL_WINDOW, LADDER[0], LADDER[1], LADDER[2]],
                    FALL_HOP,
                    FALL_DEPTH,
                    FALL_LEVEL,
                );
                let mut fall_rows: Arc<Vec<analysis::TrailRow>> = Arc::new(Vec::new());
                let mut fall_drawn: Option<u64> = None;
                let mut pool = entropy::Entropy::default();
                // The samples in ARRIVAL order, as rates, which is what the
                // cascade is cut from. One counter is one bar a second; two
                // is a bar every half second on average, because two tubes on
                // their own clocks interleave.
                let mut merged: VecDeque<f64> = VecDeque::with_capacity(STRIP_KEEP);
                // AND AS THEY ARRIVED, with the tube and the time, for a
                // strip cut by the clock; when each tube last spoke and
                // what it said. See analysis::tiers_arrivals.
                let mut arrivals: VecDeque<Arrival> = VecDeque::with_capacity(STRIP_KEEP);
                let mut spoke: Vec<Option<f64>> = vec![None; tubes];
                let mut newest: Vec<Option<u32>> = vec![None; tubes];
                let mut dropped = 0usize;
                let mut random: Option<(usize, String, String, bool)> = None;
                let mut now = 0u32;
                // Whole seconds, summed across the tubes, for the spectra: a
                // period is a property of the room and every tube is looking
                // at the same room, so adding them is simply more signal on
                // one time base.
                let mut sec_bin: Option<i64> = None;
                let mut sec_sum: u32 = 0;
                // WHAT THE COLLECTING METER SHOWS, AND WHERE IT HAS BEEN.
                //
                // THE ARRIVALS, NOT THE CLOSED SECONDS. This waited for a
                // second to CLOSE before it had a reading for it -- which
                // means waiting for the first sample of the NEXT second, so
                // the needle was always showing a second that had already
                // finished, and with several tubes it was whichever tube
                // happened to tick over first that ended the wait. A rolling
                // window over the arrivals themselves has a reading for the
                // second just gone the moment it is gone. See `Recent`.
                let mut recent = Recent::default();
                let mut d30 = Drift::new(30.0);
                let mut d60 = Drift::new(60.0);
                // The needle, which has mass. See `Ballistic`.
                let mut needle = Ballistic::new(0.25, 0.9);
                let mut meters = Meters::default();
                let mut was = Meters::default();
                let mut metered = Instant::now();
                let mut heard = Instant::now();
                // For the interleave measurement: when the previous sample
                // landed, and which tube it came from.
                let mut last: Option<(usize, f64)> = None;
                let mut gaps = (0.0f64, 0u32);
                let mut replaying = true;
                let mut sent = Instant::now() - Duration::from_secs(1);
                // WHAT THE COUNT LOG FILLED, before the replay's first
                // second: how many seconds, at the head of everything
                // kept. See `seconds_from_log`.
                let mut filled = 0usize;
                let mut fill_tried = false;
                // THE TEMPERATURES: each counter's newest, and its ten days
                // -- what the log has, read every few minutes, and after
                // it what has arrived since. The drums are made again when
                // either changes, and counted so the canvas knows.
                let mut temps: Vec<Option<f64>> = vec![None; tubes];
                let mut temp_days: Vec<Vec<(f64, f64)>> = vec![Vec::new(); tubes];
                let mut drums: Arc<Vec<Option<TempDrum>>> = Arc::new(Vec::new());
                let mut drums_made = 0u64;
                let mut drums_stale = false;
                let mut logs_read: Option<Instant> = None;

                // A SHORT POLL AND A COUNTED SILENCE, rather than a long
                // blocking read. The needle has to move between samples and
                // the snapshot is too heavy to send at that rate, so this
                // wakes twelve times a second whatever the counters are
                // doing. `Poll` is what keeps "nothing yet" apart from "the
                // server has gone" -- with `next` they are the same `None`,
                // and every one of these wake-ups would have read as the
                // counter stopping.
                loop {
                    let event = match client.poll(Duration::from_millis(METER_MS)) {
                        Poll::Event(e) => {
                            heard = Instant::now();
                            Some(e)
                        }
                        // Nothing on the wire. Still a chance to move the
                        // needle -- and, after long enough, the end.
                        Poll::Idle => {
                            if heard.elapsed() >= ADRIFT_AFTER {
                                break;
                            }
                            None
                        }
                        Poll::Closed => break,
                    };
                    if let Some(event) = event {
                        match event {
                            Event::Sample { who, when, counts } => {
                                let who = who.min(tubes - 1);
                                // THE REPLAY BEGINS WHERE THE SERVICE'S
                                // MEMORY DOES, which after a restart is
                                // minutes ago, and the count log has the
                                // hours before. They go in first, ending
                                // where this second begins, so the long
                                // averages are full and the coarse bars
                                // are drawn from the start. ONE TUBE ONLY:
                                // with several, the windows and the strip
                                // are kept by tube and by arrival, and a
                                // row of the log is neither.
                                if !fill_tried {
                                    fill_tried = true;
                                    if tubes == 1 {
                                        let log = longdrum::Counts::load(&dir, when - FILL_REACH, when);
                                        let bin = longdrum::DAY_BIN;
                                        let bins = log.binned(when - FILL_REACH, when, bin);
                                        let seconds = seconds_from_log(&bins, bin as usize, FILL_JOIN);
                                        filled = seconds.len();
                                        for (k, (rate, dealt)) in seconds.iter().enumerate() {
                                            let then = when - (filled - k) as f64;
                                            all.add(then, *dealt);
                                            each[0].add(then, *dealt);
                                            merged.push_back(*rate);
                                        }
                                    }
                                }
                                all.add(when, counts);
                                each[who].add(when, counts);
                                if let Some((prev, t)) = last {
                                    if prev != who && when > t {
                                        gaps.0 += when - t;
                                        gaps.1 += 1;
                                    }
                                }
                                last = Some((who, when));
                                // A sample is the tube answering, whatever
                                // was said of it before.
                                spoke[who] = Some(when);
                                newest[who] = Some(counts);
                                present[who] = true;
                                if arrivals.len() == STRIP_KEEP {
                                    arrivals.pop_front();
                                }
                                arrivals.push_back(Arrival { who, when, counts });
                                if merged.len() == STRIP_KEEP {
                                    merged.pop_front();
                                    dropped += 1;
                                }
                                merged.push_back(counts as f64);
                                recent.push(when, counts);
                                now = counts;
                                let this = when.floor() as i64;
                                match sec_bin {
                                    Some(b) if b == this => sec_sum += counts,
                                    Some(_) => {
                                        // The SPECTRA still want whole seconds --
                                        // a period is a property of the room on
                                        // one time base -- and only they do. The
                                        // meters no longer wait for this.
                                        for r in ladder.iter_mut() {
                                            r.add(sec_sum);
                                        }
                                        fall.add(sec_sum);
                                        sec_bin = Some(this);
                                        sec_sum = counts;
                                    }
                                    None => {
                                        sec_bin = Some(this);
                                        sec_sum = counts;
                                    }
                                }
                                // NOT DURING THE REPLAY. The server's pool holds
                                // the counts since its last draw; pouring hours of
                                // history into this one would have it claim a line
                                // the moment the window opened.
                                if !replaying {
                                    pool.add(counts);
                                }
                            }
                            Event::Live => replaying = false,
                            // A tube joined, or came back. Its slot is its
                            // serial's, so a counter that was unplugged and put
                            // back resumes its own colour and its own windows
                            // rather than appearing as a stranger.
                            Event::Counter { who, .. } => {
                                id = client.identity().clone();
                                tubes = id.len().max(1);
                                while each.len() < tubes {
                                    each.push(Windows::new(&id.spans));
                                }
                                present.resize(tubes, false);
                                spoke.resize(tubes, None);
                                newest.resize(tubes, None);
                                temps.resize(tubes, None);
                                temp_days.resize(tubes, Vec::new());
                                if let Some(p) = present.get_mut(who) {
                                    *p = true;
                                }
                                each[who] = Windows::new(&id.spans);
                                spoke[who] = None;
                                newest[who] = None;
                                // The gap is measured afresh: what it was
                                // before the tube left is not what it is now.
                                gaps = (0.0, 0);
                                last = None;
                            }
                            Event::Gone { who } => {
                                if let Some(p) = present.get_mut(who) {
                                    *p = false;
                                }
                                gaps = (0.0, 0);
                                last = None;
                            }
                            // The service is reading a flash and nothing will
                            // be counted until it is done. Until the first
                            // sample there is no panel to spoil, so the note
                            // is the window; after it, the panel carries on.
                            Event::Note { text } => {
                                if !text.is_empty() && recent.newest().is_none() {
                                    let _ = out.try_send(Message::Adrift(text));
                                }
                            }
                            Event::Random { who, hex, at, suspect } => {
                                random = Some((who.min(tubes - 1), hex, at, suspect));
                                pool.reset();
                            }
                            // A row of the log, which the log has; the
                            // table under the panel is the trend's now.
                            Event::Row { .. } => {}
                            // A counter's temperature: its thermometer's
                            // reading, and one more point on its drum.
                            Event::Temp { who, when, celsius } => {
                                if who < tubes && celsius.is_finite() {
                                    if temps[who].is_none() {
                                        // The first of a counter's: its
                                        // days are in the log, and wanted.
                                        logs_read = None;
                                    }
                                    temps[who] = Some(celsius);
                                    temp_days[who].push((when, celsius));
                                    drums_stale = true;
                                }
                            }
                        }
                    }
                    if replaying {
                        continue;
                    }
                    // ---- the meters, on their own beat ------------------
                    //
                    // BEFORE THE SNAPSHOT AND INDEPENDENT OF IT. This is the
                    // part that has to be quick: a rolling read of the last
                    // one, three and thirty seconds of arrivals, and one step
                    // of the needle toward the three-second one.
                    let dt = metered.elapsed().as_secs_f64();
                    if dt >= METER_MS as f64 / 1000.0 {
                        metered = Instant::now();
                        // The window ends NOW, not at the last sample: a tube
                        // that has gone quiet has to show as the room going
                        // quiet, and it cannot if the window follows it.
                        // Never ahead of the newest sample, though, or a
                        // replay would read its own history as stale.
                        let at = recent
                            .newest()
                            .map(|t| clock::now().max(t))
                            .unwrap_or_else(clock::now);
                        meters.live = recent.rate(at, 1.0);
                        meters.live3 = recent.rate(at, NEEDLE_SPAN);
                        meters.live30 = recent.rate(at, POINTER_SPAN);
                        // THE BUGS FOLLOW THE NEEDLE, not the raw second.
                        // They are the range the needle has been bouncing
                        // between, and a range drawn around a number the
                        // needle never showed is a range of nothing.
                        if let Some(v) = meters.live3 {
                            meters.needle = Some(needle.push(v, dt));
                            d30.push(v, dt);
                            d60.push(v, dt);
                        } else {
                            meters.needle = needle.at();
                        }
                        meters.range30 = d30.range();
                        meters.range60 = d60.range();
                        if meters.worth_sending(&was) {
                            was = meters;
                            let _ = out.try_send(Message::Moved(meters));
                        }
                    }
                    if sent.elapsed() < Duration::from_millis(900) {
                        continue;
                    }
                    sent = Instant::now();
                    let series: Vec<f64> = merged.iter().copied().collect();
                    // WHICH TUBES ARE ANSWERING, at the moment being drawn: not
                    // given up by the service, and heard from within
                    // QUIET_AFTER. Never ahead of the newest sample, for the
                    // reason the meters are not.
                    let at = recent
                        .newest()
                        .map(|t| clock::now().max(t))
                        .unwrap_or_else(clock::now);
                    let gone: Vec<bool> = present.iter().map(|p| !p).collect();
                    let live = answering(&spoke, &gone, at);
                    let answering_now = live.iter().filter(|l| **l).count();
                    // Whole seconds BY THE CLOCK, and one tier below them for
                    // the tubes that are answering; see
                    // analysis::tiers_arrivals.
                    // The second after the newest, by the clock.
                    let clock_end = arrivals
                        .iter()
                        .map(|a| a.when)
                        .fold(f64::MIN, f64::max)
                        .floor() as i64
                        + 1;
                    let (strip, sources, strip_end, strip_shift) = if tubes > 1 {
                        arrivals.make_contiguous();
                        let s = tiers_arrivals(arrivals.as_slices().0, &live, STRIP_COLS);
                        // Cut by the clock; the interleave, when there is
                        // one, has the last seconds to itself.
                        let held = if s.live > 1 { analysis::INTERLEAVE_SECONDS as i64 } else { 0 };
                        (s.tiers,
                         s.sources.iter().map(|k| k.unwrap_or(u8::MAX)).collect(),
                         clock_end - held, 0)
                    } else {
                        // Cut in samples, the newest of which is this second.
                        let n = (dropped + series.len()) as i64;
                        let mut strip =
                            tiers_with(&series, dropped, STRIP_COLS, LADDER[0], TIERS, 1.0);
                        if filled > 0 {
                            blank_fine(&mut strip, n, filled as i64);
                        }
                        (strip, Vec::new(), n, clock_end - n)
                    };
                    let headline = mean_of(&all, HEADLINE, tubes)
                        .or_else(|| id.spans.last().and_then(|s| mean_of(&all, *s, tubes)));
                    // THE LOG, READ AGAIN EVERY FEW MINUTES and not every
                    // second: ten days of temperatures are thirty thousand
                    // lines. What a counter has said since the log's last
                    // line is kept after it -- by a second and more, the
                    // log's stamps being whole seconds -- so the drum does
                    // not wait for the next reading of the file.
                    if logs_read.is_none_or(|t| t.elapsed() >= LOG_REREAD) {
                        logs_read = Some(Instant::now());
                        let since = at - (TEMP_DAYS as f64 + 1.0) * 86400.0;
                        for k in 0..tubes {
                            let Some(serial) = id.counters.get(k).map(|c| c.serial_no.as_str())
                            else {
                                continue;
                            };
                            if temps[k].is_none() {
                                continue;
                            }
                            let mut days = log::read_temps(&dir, serial, since);
                            let last = days.last().map(|d| d.0).unwrap_or(f64::MIN);
                            days.extend(temp_days[k].iter().filter(|d| d.0 > last + 1.0));
                            temp_days[k] = days;
                            drums_stale = true;
                        }
                    }
                    while let Ok((d, m)) = long_in.try_recv() {
                        days = Arc::new(d);
                        months = Arc::new(m);
                        long_made += 1;
                    }
                    if drums_stale {
                        drums_stale = false;
                        drums_made += 1;
                        drums = Arc::new(
                            (0..tubes)
                                .map(|k| {
                                    temps[k].map(|_| temp_drum(&temp_days[k], at, TEMP_COLS, TEMP_DAYS))
                                })
                                .collect(),
                        );
                    }
                    // The rows, worked out when there is a new one to show.
                    if fall.newest() != fall_drawn {
                        fall_drawn = fall.newest();
                        fall_rows = Arc::new(fall.rows());
                    }
                    let shot = Snapshot {
                        counters: id.counters.clone(),
                        averages: id
                            .spans
                            .iter()
                            .map(|s| {
                                (*s, mean_of(&all, *s, tubes), sigma_of(&all, *s, tubes))
                            })
                            .collect(),
                        // A TUBE THAT HAS STOPPED ANSWERING READS `--`, not
                        // its last number. A stale reading on a dial is worse
                        // than no reading: it is the instrument claiming to
                        // still be measuring.
                        per: (0..tubes)
                            .map(|k| {
                                if !live.get(k).copied().unwrap_or(false) {
                                    return None;
                                }
                                each[k].average(HEADLINE).or_else(|| {
                                    id.spans.last().and_then(|s| each[k].average(*s))
                                })
                            })
                            .collect(),
                        latest: (0..tubes)
                            .map(|k| {
                                newest.get(k).copied().flatten()
                                    .filter(|_| live.get(k).copied().unwrap_or(false))
                            })
                            .collect(),
                        live: answering_now,
                        elapsed: all.elapsed(),
                        headline,
                        headline_sigma: headline.and_then(|_| sigma_of(&all, HEADLINE, tubes)),
                        now,
                        total: all.total,
                        // An interleave is between tubes that are answering.
                        phase: (gaps.1 > 0 && answering_now > 1)
                            .then(|| gaps.0 / gaps.1 as f64),
                        strip,
                        sources,
                        samples: (dropped + merged.len()) as i64,
                        every: log::DEFAULT_LOG_EVERY.round() as i64,
                        layers: ladder
                            .iter()
                            .map(|r| {
                                let rel = r.relative();
                                Layer {
                                    window: r.window,
                                    rel,
                                    luck: r.chance_max(),
                                }
                            })
                            .collect(),
                        fall: fall_rows.clone(),
                        fall_made: fall.newest().unwrap_or(0),
                        fall_age: fall.age(),
                        fall_luck: fall.chance_max() as f32,
                        strip_end,
                        strip_shift,
                        random: random.clone(),
                        pool: entropy::pool_status(&pool, "next in "),
                        temps: temps.clone(),
                        drums: drums.clone(),
                        drums_made,
                        days: days.clone(),
                        months: months.clone(),
                        long_made,
                    };
                    if out.try_send(Message::Update(Box::new(shot))).is_err() {
                        // The interface is gone, or a second behind and not
                        // catching up. The next second's snapshot supersedes
                        // this one, so there is nothing to retry.
                        continue;
                    }
                }
                let _ = out.try_send(Message::Adrift(
                    "the counter stopped -- waiting for it to come back".into(),
                ));
            }
        });
    })
}


// ------------------------------------------------------------------- skin ---

/// The panel's colours, which follow the desktop's.
///
/// COPAL WRITES DOWN WHICH THEME IS ON, so this asks rather than guesses:
/// `~/.config/copal/current/theme/theme.conf` is the active theme's own file,
/// carrying its NAME and whether it is a light or a dark one. A desktop that
/// does not have it falls back to dark, which is what an instrument panel is
/// by default.
///
/// THE DIAL FACES STAY DARK IN BOTH. Antiquity's own note about itself is that
/// it is "dark chrome around light paper", and a black-faced gauge on paper is
/// what the instruments this borrows from actually look like. Inverting the
/// faces to match the page would make them worse, not more consistent.
#[derive(Debug, Clone)]
struct Skin {
    name: String,
    dark: bool,
    bg: Color,
    fg: Color,
    dim: Color,
    faint: Color,
    face: Color,
    bezel: Color,
    hud: Color,
    bands: [Color; 5],
    tubes: [Color; 10],
    layers: [Color; 3],
    cyan: Color,
    warn: Color,
    /// THE MARKS ON A DIAL FACE ARE NOT THE MARKS ON THE PAGE. The face is
    /// dark in both skins -- a black-faced gauge is what the instruments this
    /// borrows from look like, and Antiquity's own note about itself is that
    /// it is dark chrome around light paper. So a light skin needs two sets:
    /// dark colours for text on paper, and bright ones for needles and bands
    /// on the face. A single set cannot serve both; the first attempt drew
    /// near-black bands on a near-black face.
    face_bands: [Color; 5],
    face_tubes: [Color; 10],
    /// How solidly the spectrum layers are laid over one another. Paper takes
    /// more than a dark panel does before a colour reads as a colour.
    layer_alpha: f32,
}

fn rgb(hex: u32) -> Color {
    Color::from_rgb8(
        ((hex >> 16) & 0xff) as u8,
        ((hex >> 8) & 0xff) as u8,
        (hex & 0xff) as u8,
    )
}

impl Skin {
    /// The instrument at night: what this panel has always looked like.
    fn dark() -> Skin {
        Skin {
            name: "dark".into(),
            dark: true,
            bg: rgb(0x1e1e2e),
            fg: rgb(0xccd6eb),
            dim: rgb(0x9ea3b8),
            faint: rgb(0x73788c),
            face: rgb(0x0a0d14),
            bezel: rgb(0x9ea8bd),
            hud: rgb(0x8cf2e6),
            bands: [
                rgb(0x739ed9), // attenuated -- cold, and deliberately not green
                rgb(0x66d98c), // nominal
                rgb(0xf2d859), // advisory
                rgb(0xfa9e40), // warning
                rgb(0xf75257), // deadly
            ],
            tubes: [
                rgb(0x8ccbfa), rgb(0xd9b3ff), rgb(0x8ceda6), rgb(0xfcbf73),
                rgb(0x73ebeb), rgb(0xfc9ec7), rgb(0xd1e680), rgb(0xfa8c85),
                rgb(0x80c7b8), rgb(0xc2c2f5),
            ],
            layers: [rgb(0x66bfff), rgb(0x73f28c), rgb(0xff7373)],
            cyan: rgb(0x73d1eb),
            warn: rgb(0xfac959),
            face_bands: [
                rgb(0x739ed9), rgb(0x66d98c), rgb(0xf2d859),
                rgb(0xfa9e40), rgb(0xf75257),
            ],
            face_tubes: [
                rgb(0x8ccbfa), rgb(0xd9b3ff), rgb(0x8ceda6), rgb(0xfcbf73),
                rgb(0x73ebeb), rgb(0xfc9ec7), rgb(0xd1e680), rgb(0xfa8c85),
                rgb(0x80c7b8), rgb(0xc2c2f5),
            ],
            layer_alpha: 0.55,
        }
    }

    /// Antiquity's helios: dark instruments on light paper.
    fn antiquity() -> Skin {
        Skin {
            name: "antiquity".into(),
            dark: false,
            bg: rgb(0xfce2ab),
            fg: rgb(0x1e2a3a),
            dim: rgb(0x6b5a30),
            faint: rgb(0x8a7748),
            face: rgb(0x1c1c1c),
            bezel: rgb(0x87704f),
            hud: rgb(0x1e6b63),
            // Darker and more saturated than the dark skin's: these are read
            // against paper, where a pale green is no colour at all.
            bands: [
                rgb(0x2d5a8a), // attenuated
                rgb(0x3d7a2e), // nominal
                rgb(0x8a6a12), // advisory
                rgb(0xa33b20), // warning
                rgb(0x7b2d3e), // deadly
            ],
            tubes: [
                rgb(0x1e4d7a), rgb(0x6b3a7a), rgb(0x2e6b3a), rgb(0x9e5a12),
                rgb(0x1e6b6b), rgb(0x94304f), rgb(0x5c6b1f), rgb(0xa33b20),
                rgb(0x2d5c52), rgb(0x4a4a8a),
            ],
            layers: [rgb(0x1e4d8a), rgb(0x2e6b2e), rgb(0xa33b20)],
            cyan: rgb(0x1e5c6b),
            warn: rgb(0x8a5a12),
            // On the face, where the background is near-black in both skins.
            face_bands: [
                rgb(0x8ab4e6), rgb(0x7ad991), rgb(0xf0cf6b),
                rgb(0xf5a259), rgb(0xf26d72),
            ],
            face_tubes: [
                rgb(0x9ccbf5), rgb(0xd4b0f0), rgb(0x9ae0a8), rgb(0xf5c581),
                rgb(0x84dede), rgb(0xf2a3c4), rgb(0xd6e089), rgb(0xf29a94),
                rgb(0x93c9bd), rgb(0xc4c4ef),
            ],
            layer_alpha: 0.78,
        }
    }

    /// What the desktop is wearing, or dark if it will not say.
    fn detect() -> Skin {
        let home = std::env::var("HOME").unwrap_or_default();
        let conf = std::path::PathBuf::from(home)
            .join(".config/copal/current/theme/theme.conf");
        let Ok(text) = std::fs::read_to_string(&conf) else {
            return Skin::dark();
        };
        let field = |key: &str| -> Option<String> {
            text.lines()
                .find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('='))
                .map(|v| {
                    v.split('#')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .trim_matches('"')
                        .to_string()
                })
        };
        let mut skin = match field("VARIANT").as_deref() {
            Some("light") => Skin::antiquity(),
            _ => Skin::dark(),
        };
        if let Some(n) = field("NAME").filter(|n| !n.is_empty()) {
            skin.name = n;
        }
        skin
    }

    fn named(what: &str) -> Skin {
        match what {
            "dark" => Skin::dark(),
            "light" | "antiquity" => Skin::antiquity(),
            _ => Skin::detect(),
        }
    }

    /// A band as it reads on a dial face.
    fn face_colour(&self, b: Band) -> Color {
        match b {
            Band::Attenuated => self.face_bands[0],
            Band::Nominal => self.face_bands[1],
            Band::Advisory => self.face_bands[2],
            Band::Warning => self.face_bands[3],
            Band::Deadly => self.face_bands[4],
        }
    }

    /// A tube's colour as it reads on a dial face.
    fn face_tube(&self, k: usize) -> Color {
        self.face_tubes[k % self.face_tubes.len()]
    }

    fn colour(&self, b: Band) -> Color {
        match b {
            Band::Attenuated => self.bands[0],
            Band::Nominal => self.bands[1],
            Band::Advisory => self.bands[2],
            Band::Warning => self.bands[3],
            Band::Deadly => self.bands[4],
        }
    }

    fn tube(&self, k: usize) -> Color {
        self.tubes[k % self.tubes.len()]
    }

    /// The wash behind every other cascade tier, which marks the hand-over
    /// from one resolution to the next.
    ///
    /// LIGHTER ON A DARK PANEL AND DARKER ON A LIGHT ONE. A fixed tint that
    /// reads as a panel on one theme reads as a stain on the other, and this
    /// is the one place the two skins need opposite treatment rather than
    /// different values.
    fn tier_wash(&self) -> Color {
        if self.dark {
            Color { a: 0.05, ..self.fg }
        } else {
            Color { a: 0.07, ..rgb(0x3a2f18) }
        }
    }

    /// An iced theme carrying this skin's page colours, so the widgets that
    /// draw their own background agree with the ones that do not.
    fn theme(&self) -> Theme {
        Theme::custom(
            self.name.clone(),
            iced::theme::Palette {
                background: self.bg,
                text: self.fg,
                primary: self.bands[1],
                success: self.bands[1],
                warning: self.bands[2],
                danger: self.bands[4],
            },
        )
    }
}

// ----------------------------------------------------------------- colours ---


// ------------------------------------------------------------------- tests ---
#[cfg(test)]
mod tests {
    use super::*;
    use radbeeper::drum::{STRETCH_LONG, STRETCH_MIDDLE};

    /// THE FLOOR IS SOLVED, NOT PICKED. It is the period at which the
    /// SHORTEST window's bins are still a bar apart -- and because that floor
    /// sets the span of the axis, and the span sets the floor, it is implicit
    /// and has to be iterated to. A hand-picked 30s threw away an octave the
    /// 512-second window could honestly have shown.
    #[test]
    fn the_shortest_window_sets_the_axis_and_settles_where_its_bins_fit() {
        let p = period_floor(512, 32768);
        assert!(p > 5.0 && p < 10.0, "around seven seconds, got {}", p);
        // Self-consistent: at that floor, the shortest window's own limit IS
        // the floor. This is the fixed point, checked rather than asserted.
        let back = layer_floor(512, 512, 32768);
        assert!((back - p).abs() < 0.05, "floor {} vs layer {}", p, back);
    }

    /// Each window covers the band it is good for, and they hand over.
    #[test]
    fn a_longer_window_starts_later_and_ends_later() {
        let (s, l) = (512, 32768);
        let short = layer_floor(512, s, l);
        let mid = layer_floor(4096, s, l);
        let long = layer_floor(32768, s, l);
        assert!(short < mid && mid < long, "{} {} {}", short, mid, long);
        // Eight times the window is eight times the floor: one bar per bin is
        // a straight proportion.
        assert!((mid / short - 8.0).abs() < 1e-6);
        // And every layer still reaches its own window at the top.
        assert!(long < 32768.0, "the longest window can draw some of itself");
    }

    /// A PNG a reader will take: the signature, the three chunks with
    /// their checksums, and the pixels back out of the stored blocks. The
    /// two checksums are held to the values everybody's are.
    #[test]
    fn a_picture_is_written_as_a_png_that_reads_back() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        // Wider than one stored block holds, so there are two.
        let (w, h) = (300u32, 60u32);
        let rgba: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
        let png = png_of(w, h, &rgba);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        let mut at = 8;
        let mut names = Vec::new();
        let mut data = Vec::new();
        while at < png.len() {
            let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
            let body = &png[at + 4..at + 8 + len];
            let sum = u32::from_be_bytes(png[at + 8 + len..at + 12 + len].try_into().unwrap());
            assert_eq!(crc32(body), sum, "a chunk's checksum is of its name and its body");
            names.push(String::from_utf8_lossy(&body[..4]).into_owned());
            if &body[..4] == b"IHDR" {
                assert_eq!(&body[4..12], &[0, 0, 1, 44, 0, 0, 0, 60]);
                assert_eq!(&body[12..], &[8, 6, 0, 0, 0]);
            }
            if &body[..4] == b"IDAT" {
                data = body[4..].to_vec();
            }
            at += 12 + len;
        }
        assert_eq!(names, ["IHDR", "IDAT", "IEND"]);
        // The stored blocks, taken apart again.
        assert_eq!(&data[..2], &[0x78, 0x01]);
        let (mut at, mut raw, mut blocks) = (2, Vec::new(), 0);
        loop {
            let last = data[at];
            let len = u16::from_le_bytes([data[at + 1], data[at + 2]]);
            assert_eq!(!len, u16::from_le_bytes([data[at + 3], data[at + 4]]));
            raw.extend_from_slice(&data[at + 5..at + 5 + len as usize]);
            at += 5 + len as usize;
            blocks += 1;
            if last == 1 {
                break;
            }
        }
        assert_eq!(blocks, 2);
        assert_eq!(&data[at..], &adler32(&raw).to_be_bytes());
        let row = w as usize * 4 + 1;
        assert_eq!(raw.len(), row * h as usize);
        for y in 0..h as usize {
            assert_eq!(raw[y * row], 0, "no row is filtered");
            assert_eq!(&raw[y * row + 1..(y + 1) * row], &rgba[y * (row - 1)..(y + 1) * (row - 1)]);
        }
        // And a size is two numbers with an x between them.
        assert_eq!(parse_size("760x900"), Some(iced::Size::new(760.0, 900.0)));
        assert_eq!(parse_size("760"), None);
        assert_eq!(parse_size("0x900"), None);
    }

    /// The thermometers stand against the right edge without overlapping,
    /// the column is at the foot at 50 F and at the top at 100 F and held
    /// there beyond, and one thermometer costs the dials next to nothing.
    #[test]
    fn a_thermometer_is_small_and_its_scale_does_not_move() {
        let (a, b) = (thermo_slot(700.0, 0, 2), thermo_slot(700.0, 1, 2));
        assert_eq!(a.x + a.width, b.x);
        assert_eq!(b.x + b.width, 700.0);
        assert_eq!(thermo_slot(700.0, 0, 1), b);
        assert_eq!(thermo_level(10.0), THERMO_FOOT);
        assert_eq!(thermo_level(-5.0), THERMO_FOOT);
        assert!((thermo_level(37.0 + 7.0 / 9.0) - THERMO_TOP).abs() < 1e-3);
        assert_eq!(thermo_level(60.0), THERMO_TOP);
        let middle = thermo_level(23.0 + 8.0 / 9.0);
        assert!((middle - (THERMO_TOP + THERMO_FOOT) / 2.0).abs() < 1e-3, "75 F is half way");
        assert!(THERMO_H <= CLUSTER_H, "it stands inside the smallest dial band");
        let size = iced::Size::new(760.0, 900.0);
        let (none, one) = (dial_scale(size, 1, 0), dial_scale(size, 1, 1));
        assert!(one <= none && none - one < 0.1, "{} against {}", one, none);
        assert!(dial_scale(size, 3, 3) < one);
        assert_eq!(dial_scale(iced::Size::new(560.0, 400.0), 2, 2), 1.0);
        assert_eq!(both_ways(26.0), "78.8\u{b0}F 26.0\u{b0}C");
    }

    /// The temperature drum's paper: shut it takes nothing, open it takes
    /// the smaller part of what the charts had, the charts still do not
    /// overlap, and the ten lines stand a track apart with today's lowest.
    #[test]
    fn the_temperature_drum_is_cut_from_the_charts_and_ruled_in_ten() {
        for (height, cluster) in [(900.0f32, 250.0f32), (640.0, 170.0), (400.0, 156.0)] {
            let temp = temp_room(height, cluster);
            assert!(temp > 0.0 && temp <= TEMP_ROOM_MAX);
            assert!(temp < (height - cluster) * 0.5, "{} of {}", temp, height - cluster);
            let r = regions(height, cluster, true, temp);
            assert_eq!(r.temp, (cluster, temp));
            assert_eq!(r.ground.0, cluster + temp);
            assert!(r.ground.0 + r.ground.1 + ROW_H <= r.cascade.0 + 1e-3);
            assert_eq!(regions(height, cluster, true, 0.0).ground.0, cluster);
        }
        let paper = 210.0;
        let pitch = temp_pitch(paper);
        assert!((temp_line(paper, 0) - (paper - pitch)).abs() < 1e-3);
        assert!((temp_line(paper, 0) - temp_line(paper, 1) - pitch).abs() < 1e-3);
        // Half a track of margin over the oldest line's own track.
        assert!((temp_line(paper, TEMP_DAYS - 1) - pitch).abs() < 1e-3);
        assert_eq!(temp_label_every(pitch), 1);
        assert_eq!(temp_label_every(6.5), 2);
        assert_eq!(temp_label_every(0.0), TEMP_DAYS);
    }

    /// The pen is green inside the track, hotter the further out, the same
    /// either side of the line, and hot only beyond the track's edge.
    #[test]
    fn the_temperature_pen_is_hot_only_out_of_its_track() {
        let edge = temp_shade(0.5);
        assert!(temp_shade(0.0) < edge);
        assert!(temp_shade(0.0) > 0, "a steady room is still a line that can be seen");
        assert_eq!(temp_shade(-0.3), temp_shade(0.3));
        for pair in [0.0f32, 0.1, 0.25, 0.5, 0.7, 0.9, 2.0].windows(2) {
            assert!(temp_shade(pair[0]) <= temp_shade(pair[1]));
        }
        // The greens end before yellow does: see `drum::heat`.
        assert!((edge as f32) < 0.76 * SHADES as f32);
        assert!(temp_shade(0.7) as f32 > 0.76 * SHADES as f32);
        assert_eq!(temp_shade(1.0), SHADES - 1);
        assert_eq!(temp_shade(-40.0), SHADES - 1);
    }

    /// What the words over the drum say, and that they give way to the
    /// width; a track is a difference, so 0.10 C is 0.18 F.
    #[test]
    fn the_drum_says_what_a_track_is_worth() {
        let drum = temp_drum(&[(1_700_000_000.0, 26.0)], 1_700_000_000.0, TEMP_COLS, TEMP_DAYS);
        assert_eq!(drum.lines.len(), TEMP_DAYS);
        let long = temp_words(&drum, "", 2000.0);
        assert!(long.contains("one track = 0.10 \u{b0}C (0.18 \u{b0}F)"), "{}", long);
        assert!(long.contains("78.8\u{b0}F 26.0\u{b0}C"), "{}", long);
        assert!(temp_words(&drum, "B", 2000.0).starts_with("temperature B"));
        let short = temp_words(&drum, "", 100.0);
        assert_eq!(short, "one track = 0.10 \u{b0}C (0.18 \u{b0}F)");
        let mid = temp_words(&drum, "", 420.0);
        assert!(mid.len() < long.len() && mid.len() > short.len());
    }

    /// A click on a thermometer opens its drum and a second shuts it; the
    /// key goes round the counters that have a temperature and then shuts.
    #[test]
    fn a_click_opens_and_shuts_and_the_key_goes_round() {
        let have = [0usize, 2];
        assert_eq!(next_open(None, Some(2), &have), Some(2));
        assert_eq!(next_open(Some(2), Some(2), &have), None);
        assert_eq!(next_open(Some(2), Some(0), &have), Some(0));
        assert_eq!(next_open(None, Some(1), &have), None, "a counter with no temperature");
        assert_eq!(next_open(None, None, &have), Some(0));
        assert_eq!(next_open(Some(0), None, &have), Some(2));
        assert_eq!(next_open(Some(2), None, &have), None);
        assert_eq!(next_open(None, None, &[]), None);
    }

    /// A long paper's axis is the logarithm of the period between its two
    /// ends; the long end is the longest period a finished line has, and a
    /// third of the span when there is none; its named periods are on it
    /// in order with the ends first and last; and what is off it has no
    /// place.
    #[test]
    fn a_long_paper_has_its_own_axis() {
        assert_eq!(long_ends(Paper::Day, &[]), (28800.0, 120.0));
        assert_eq!(long_ends(Paper::Month, &[]).1, 1200.0);
        // An unfinished line does not set the end; a finished one does.
        let mut young = long_row(0.0).unwrap();
        young.whole = false;
        young.bands = vec![(4000.0, 1.0), (120.0, 1.0)];
        let mut done = long_row(0.0).unwrap();
        done.bands = vec![(27000.0, 1.0), (120.0, 1.0)];
        assert_eq!(long_ends(Paper::Day, &[Some(young.clone())]).0, 28800.0);
        assert_eq!(long_ends(Paper::Day, &[Some(young), None, Some(done)]).0, 27000.0);
        for paper in [Paper::Day, Paper::Month] {
            let ends = long_ends(paper, &[]);
            let (long, short) = ends;
            assert_eq!(long_place(ends, long), Some(0.0));
            assert_eq!(long_place(ends, short), Some(1.0));
            let middle = long_place(ends, (long * short).sqrt()).unwrap();
            assert!((middle - 0.5).abs() < 1e-4, "{}", middle);
            assert_eq!(long_place(ends, long * 2.0), None);
            assert_eq!(long_place(ends, short / 2.0), None);
            assert_eq!(long_place(ends, 0.0), None);
            let ticks = long_ticks(paper, ends);
            assert_eq!(ticks[0].0, long);
            assert_eq!(ticks[ticks.len() - 1].0, short);
            for pair in ticks.windows(2) {
                assert!(long_place(ends, pair[0].0).unwrap() < long_place(ends, pair[1].0).unwrap());
            }
        }
        let names = |paper| -> Vec<String> {
            long_ticks(paper, long_ends(paper, &[])).into_iter().map(|t| t.1).collect()
        };
        assert_eq!(names(Paper::Day), ["8h", "3h", "1h", "20m", "5m", "2m"]);
        assert_eq!(names(Paper::Month), ["10d", "3d", "1d", "6h", "1h", "20m"]);
        assert_eq!(period_name(45.0), "45s");
        assert_eq!(period_name(9.6 * 86400.0), "10d");
    }

    fn long_row(start: f64) -> Option<LongRow> {
        Some(LongRow {
            start,
            seconds: 86400.0,
            covered: 1.0,
            whole: true,
            cps: 0.7,
            bands: vec![(28800.0, 1.0), (120.0, 1.0)],
        })
    }

    /// The papers share the ground: with nothing to show the live drum has
    /// all of it; a paper is its head, its clear ground and its lines; the
    /// month paper is over the day paper and the live drum is at the foot,
    /// with the larger part, and nothing between them.
    #[test]
    fn the_ground_is_shared_out_and_the_live_drum_keeps_the_foot() {
        let full = FALL_DEPTH;
        assert_eq!(long_lines(286.0, full, 0, 0), (0, 0));
        assert_eq!(papers((100.0, 286.0), 0, 0), [(100.0, 0.0), (100.0, 0.0), (100.0, 286.0)]);
        // One line is one line, and has its paper.
        assert_eq!(long_lines(286.0, full, 1, 0), (1, 0));
        let (day, month) = long_lines(286.0, full, 30, 12);
        assert!(day >= 8 && day <= DAY_LINES && month >= 2 && month <= MONTH_LINES, "{} {}", day, month);
        let cut = papers((100.0, 286.0), day, month);
        assert_eq!(cut[0], (100.0, long_height(month)));
        assert_eq!(cut[1].0, cut[0].0 + cut[0].1);
        assert_eq!(cut[2].0, cut[1].0 + cut[1].1);
        assert!((cut[2].0 + cut[2].1 - 386.0).abs() < 1e-3, "the live drum ends at the foot");
        assert!(cut[2].1 > 286.0 * 0.4, "and keeps {} of 286", cut[2].1);
        // More room is more lines, up to what there is to show.
        let tall = long_lines(900.0, full, 30, 12);
        assert!(tall.0 > day && tall.1 >= month);
        assert_eq!(long_lines(4000.0, full, 30, 12), (30, 12));
        assert_eq!(long_lines(4000.0, full, 3, 1), (3, 1));
        // A ground too small for them has none, and the live drum has it.
        assert_eq!(long_lines(20.0, full, 30, 12), (0, 0));
        // WHAT THE LIVE DRUM IS NOT USING GOES TO THE PAPERS: a young drum
        // leaves more lines than a full one, the day paper first, and
        // never so many that the drum's own rows and reach are cut.
        let young = long_lines(286.0, 10, 30, 12);
        assert!(young.0 > day && young.1 >= month, "{:?} against {:?}", young, (day, month));
        let left = 286.0 - long_height(young.0) - long_height(young.1);
        assert!(left >= LIVE_LEAST as f32 * TRAIL_STEP + TRAIL_REACH, "{} left", left);
        assert_eq!(long_lines(286.0, 0, 30, 12), young, "no rows yet is the same as a few");
        // A ground with more than the drum's ninety-six rows of room has
        // the same to give however old the drum is.
        assert_eq!(long_lines(600.0, full, 30, 12), (30, 12));
        // And a drum that has all its rows is given nothing back: the
        // papers have then what the share alone gives them.
        let (old, new) = (long_lines(440.0, full, 30, 12), long_lines(440.0, 0, 30, 12));
        assert!(old.0 <= new.0 && old.1 <= new.1 && old != new, "{:?} {:?}", old, new);
        assert_eq!(long_height(0), 0.0);
        // Empty tracks inside the record count; beyond its oldest line, not.
        let rows = vec![long_row(3.0), None, long_row(1.0), None, None];
        assert_eq!(long_have(&rows), 3);
        assert_eq!(long_have(&[None, None]), 0);
        let words = long_words(Paper::Day, &rows, 3, 2000.0);
        assert!(words.starts_with("8h \u{b7} days \u{b7} a line a day"), "{}", words);
        assert!(words.contains("3 back to"), "{}", words);
        assert_eq!(long_words(Paper::Month, &[], 3, 10.0), "10d \u{b7} months");
    }

    /// What is open by default, what a click makes of it, and what
    /// `--show` asks.
    #[test]
    fn a_paper_is_open_or_a_tile() {
        assert!(!fold_open(Fold::Days, None, 0));
        assert!(!fold_open(Fold::Days, Some(true), 0), "nothing to show is not open");
        assert!(!fold_open(Fold::Days, None, 1));
        assert!(fold_open(Fold::Days, None, 2));
        assert!(fold_open(Fold::Days, Some(true), 1));
        assert!(!fold_open(Fold::Days, Some(false), 30));
        assert!(!fold_open(Fold::Months, None, 12));
        assert!(fold_open(Fold::Months, Some(true), 1));
        assert_eq!(show_asked("days,months:tile", "days"), Some(true));
        assert_eq!(show_asked("days,months:tile", "months"), Some(false));
        assert_eq!(show_asked("days, months:tile", "temp"), None);
        assert_eq!(show_asked("temp:tile", "temp"), Some(false));
    }

    /// The tiles are under the readout and right of the dials, side by
    /// side inside the band; a band with no room under its readout has
    /// none, and a narrow one has as many as fit.
    #[test]
    fn the_tiles_fit_the_dial_band_or_are_left_out() {
        let slots = tile_slots(738.0, 410.0, 250.0, 0.0, 3);
        assert_eq!(slots.len(), 3);
        for pair in slots.windows(2) {
            assert!((pair[0].x + pair[0].width + TILE_GAP - pair[1].x).abs() < 1e-3);
        }
        for slot in &slots {
            assert!(slot.x >= 410.0 && slot.x + slot.width <= 738.0 + 1e-3);
            assert!(slot.y >= READOUT_H && slot.y + slot.height <= 250.0);
            assert!(slot.width <= TILE_W && slot.height <= TILE_H);
        }
        // The smallest dial band: the readout has all of it.
        assert!(tile_slots(538.0, 252.0, CLUSTER_H, 0.0, 3).is_empty());
        // A narrow band with height to spare: the last tiles are left out.
        let few = tile_slots(540.0, 410.0, 250.0, 0.0, 3);
        assert_eq!(few.len(), 2);
        assert!(few.iter().all(|s| s.width >= TILE_MIN_W && s.x + s.width <= 540.0 + 1e-3));
        assert!(tile_slots(738.0, 410.0, 250.0, 0.0, 0).is_empty());
        // The readings of nine tubes are two more rows over them.
        assert_eq!(tile_slots(738.0, 410.0, 274.0, 24.0, 1)[0].y, READOUT_H + 24.0);
    }

    /// The log's rows become seconds that hold exactly its counts; the run
    /// stops at a break; a short break where it meets the replay is closed
    /// and a long one means no run; and the bars finer than a row are
    /// emptied over what the log filled.
    #[test]
    fn the_log_fills_the_hours_the_replay_does_not_reach() {
        // Thirty seconds at 0.5 a second are fifteen counts, dealt evenly.
        let bins = [Some(0.2), None, Some(0.5), Some(0.7)];
        let seconds = seconds_from_log(&bins, 30, FILL_JOIN);
        assert_eq!(seconds.len(), 60, "the run after the break");
        assert_eq!(seconds[..30].iter().map(|s| s.1).sum::<u32>(), 15);
        assert_eq!(seconds[30..].iter().map(|s| s.1).sum::<u32>(), 21);
        assert!(seconds[..30].iter().all(|s| s.0 == 0.5 && s.1 <= 1));
        assert_eq!(seconds_from_log(&[Some(0.5), None, None], 30, 2).len(), 30);
        assert!(seconds_from_log(&[Some(0.5), None, None, None], 30, 2).is_empty());
        assert!(seconds_from_log(&[None, None], 30, FILL_JOIN).is_empty());
        assert!(seconds_from_log(&[], 30, FILL_JOIN).is_empty());

        // An hour of a steady rate, of which the first 3000 seconds are
        // the log's.
        let series = vec![0.5f64; 3600];
        let mut strip = tiers_with(&series, 0, STRIP_COLS, LADDER[0], TIERS, 1.0);
        let before = strip.clone();
        blank_fine(&mut strip, 3600, 3000);
        let spans = analysis::bar_spans(&strip, 3600);
        let mut emptied = 0;
        for ((tier, was), spans) in strip.iter().zip(&before).zip(&spans) {
            for ((now, then), (from, _)) in tier.values.iter().zip(&was.values).zip(spans) {
                if tier.seconds < FILL_BAR && *from < 3000 {
                    assert_eq!(*now, None, "a {}s bar at {}", tier.seconds, from);
                    emptied += then.is_some() as usize;
                } else {
                    assert_eq!(now, then, "a {}s bar at {}", tier.seconds, from);
                }
            }
        }
        assert!(emptied > 0, "some fine bars were over the log's stretch");
        assert!(strip.iter().any(|t| t.seconds >= FILL_BAR && t.values.iter().any(Option::is_some)));
    }

    /// Nothing is resolvable below the Nyquist limit of a one-second sample,
    /// however wide the screen or however short the window.
    #[test]
    fn two_seconds_is_the_floor_under_the_floor() {
        assert!(period_floor(4, 8) >= 2.0);
        assert!(layer_floor(2, 2, 4) >= 2.0);
    }

    /// The panel says the gap and what it is worth, in that order. The
    /// arithmetic behind the percentage is pinned in `analysis`, which is
    /// where it now lives so that the terminal and the exported page cannot
    /// disagree with this window about it.
    #[test]
    fn the_panel_prints_the_gap_and_what_it_is_worth() {
        assert_eq!(phase_note(0.5, 2), "\u{b7} interleave 0.50s (100%)");
        // Beside the serial: the tube's newest second, in counts; and for a
        // tube that is not answering, the same width of nothing.
        assert_eq!(reading(Some(2)), " \u{b7}     2 CPS");
        assert_eq!(reading(Some(0)), " \u{b7}     0 CPS");
        assert_eq!(reading(None), " ".repeat(12));
        assert_eq!(reading(None).chars().count(), reading(Some(0)).chars().count());
        assert_eq!(
            readings_line(&[Some(2), None, Some(0)], 3),
            "A \u{b7}     2 CPS  B              C \u{b7}     0 CPS"
        );
        assert_eq!(phase_note(0.24, 9), "\u{b7} interleave 0.24s (46%)");
    }

    /// The ground is over the counts, the axis is a line of text between
    /// them, and the column of widgets over the canvas comes out where the
    /// canvas drew.
    #[test]
    fn the_canvas_is_cut_into_charts_that_do_not_overlap() {
        for trail in [false, true] {
            for (height, cluster) in [(604.0f32, 185.0f32), (460.0, 170.0), (1000.0, 240.0)] {
                let r = regions(height, cluster, trail, 0.0);
                assert_eq!(r.ground.0, cluster);
                // The spectrum's axis is between them.
                assert!((r.ground.0 + r.ground.1 + ROW_H - r.cascade.0).abs() < 1e-3);
                assert!(r.cascade.0 + r.cascade.1 <= height);
                // The widgets: the dials, a space that is `ground_parts` of
                // what two lines leave, and the axis.
                let shared = height - cluster - 2.0 * ROW_H;
                let axis = cluster + shared * ground_parts(trail) as f32 / 100.0;
                assert!((r.ground.0 + r.ground.1 - axis).abs() < 1e-3);
            }
        }
        let (plain, with) = (regions(600.0, 180.0, false, 0.0), regions(600.0, 180.0, true, 0.0));
        assert!(with.ground.1 > plain.ground.1 && with.cascade.1 < plain.cascade.1);
        // Ninety-six rows, two pixels apart, fit on the ground of the
        // commonest window there is.
        assert!(regions(604.0, 185.0, true, 0.0).ground.1 >= FALL_DEPTH as f32 * TRAIL_STEP);
    }

    /// The pointer is over a bar, and the bar is one of a tier.
    #[test]
    fn the_pointer_is_over_one_bar_of_one_tier() {
        let tier = |columns: usize, seconds: f64| Tier {
            columns,
            seconds,
            values: vec![Some(1.0); columns],
        };
        let strip = vec![tier(10, 4.0), tier(10, 2.0), tier(12, 1.0), tier(8, 0.5)];
        // Forty bars in 400 pixels: ten pixels a bar.
        assert_eq!(bar_at(&strip, 0.0, 400.0), Some((0, 0)));
        assert_eq!(bar_at(&strip, 99.9, 400.0), Some((0, 9)));
        assert_eq!(bar_at(&strip, 100.0, 400.0), Some((1, 0)));
        assert_eq!(bar_at(&strip, 205.0, 400.0), Some((2, 0)));
        assert_eq!(bar_at(&strip, 399.9, 400.0), Some((3, 7)));
        assert_eq!(bar_at(&strip, 400.0, 400.0), None);
        assert_eq!(bar_at(&strip, -1.0, 400.0), None);
        assert_eq!(bar_at(&[], 10.0, 400.0), None);
    }

    /// What is said of the bar under the pointer: when, how long, and the
    /// two rates.
    #[test]
    fn a_bar_under_the_pointer_is_said_in_words() {
        let strip = vec![
            Tier { columns: 2, seconds: 2.0, values: vec![Some(0.5), Some(1.5)] },
            Tier { columns: 2, seconds: 1.0, values: vec![Some(1.0), None] },
            Tier { columns: 2, seconds: 0.5, values: vec![Some(3.0), None] },
        ];
        // The seconds end at 1000: the two-second bars are 994..996 and
        // 996..998, which is whatever o'clock the machine says it is.
        let when = clock::format(996.0, "%H:%M:%S");
        let said = hover_words(&strip, 1000, 0, (0, 1)).unwrap();
        // 1.5 a second is 90 CPM; with its neighbours, by the seconds each
        // covers, 0.5*2 + 1.5*2 + 1.0*1 counts in five seconds is 60.
        assert_eq!(said, format!("{} \u{b7} 2s \u{b7} trend 60.0 CPM \u{b7} bar 90.0 CPM", when));
        // A strip cut in samples says the time by what it is told the
        // first of them was.
        let later = hover_words(&strip, 1000, 3600, (0, 1)).unwrap();
        assert!(later.starts_with(&clock::format(4596.0, "%H:%M:%S")), "{}", later);
        // Nothing measured is said, and is not a nought.
        assert!(hover_words(&strip, 1000, 0, (1, 1)).unwrap().ends_with("bar nothing measured"));
        // The interleave is a reading, and has no time of its own.
        assert_eq!(hover_words(&strip, 1000, 0, (2, 0)).unwrap(), "one tube's second \u{b7} 3 counts");
        assert_eq!(hover_words(&strip, 1000, 0, (5, 0)), None);
    }

    /// A trace is coloured by how loud it is: green for the floor, hot over
    /// the luck line, and the hotter the wider.
    #[test]
    fn the_pen_is_hotter_and_wider_for_what_is_louder() {
        let luck = 8.08f32;
        assert_eq!(shade_of(0.0, luck), 0);
        // What is flat is a quarter of the way up; luck is six sevenths.
        let flat = shade_of(1.0, luck) as f32 / SHADES as f32;
        let line = shade_of(luck, luck) as f32 / SHADES as f32;
        assert!((0.24..0.30).contains(&flat), "{}", flat);
        assert!((0.83..0.88).contains(&line), "{}", line);
        assert_eq!(shade_of(1.5 * luck, luck), SHADES - 1);
        assert_eq!(shade_of(2000.0, luck), SHADES - 1);
        let mut last = 0;
        for k in 0..=120 {
            let s = shade_of(k as f32 / 10.0, luck);
            assert!(s >= last);
            last = s;
        }
        // Under the luck line the pen is green: more green in it than red
        // or blue. At the line it is yellow going orange, and over it, it
        // is hot.
        for shade in 1..(SHADES * 7 / 10) {
            let c = heat(shade);
            assert!(c.g > c.r && c.g > c.b, "shade {} is {:?}", shade, c);
        }
        let at_line = heat(shade_of(luck, luck));
        assert!(at_line.r > 0.9 && at_line.g > 0.45 && at_line.b < 0.4, "{:?}", at_line);
        let hot = heat(SHADES * 92 / 100);
        assert!(hot.r > 0.9 && hot.g < 0.5, "{:?}", hot);
        let white = heat(SHADES - 1);
        assert!(white.r > 0.9 && white.g > 0.9 && white.b > 0.85, "{:?}", white);
        assert_eq!(heat(SHADES + 5), white);
        // A GRADIENT, NOT BANDS: no step between one shade and the next is
        // more than an eighth of the way in any channel.
        for shade in 1..SHADES {
            let (a, b) = (heat(shade - 1), heat(shade));
            let step = (a.r - b.r).abs().max((a.g - b.g).abs()).max((a.b - b.b).abs());
            assert!(step < 0.13, "shade {} to {} steps {}", shade - 1, shade, step);
        }
        // No two shades are the same ink, and the pen only widens.
        for shade in 1..SHADES {
            assert_ne!(heat(shade), heat(shade - 1));
            assert!(pen(shade) > pen(shade - 1));
        }
        assert!((pen(0) - 0.6).abs() < 1e-6 && (pen(SHADES - 1) - 2.4).abs() < 1e-6);
        // The ground is the panel's, half way to black, and is not seen
        // through.
        let g = shaded(Color { r: 0.98, g: 0.88, b: 0.66, a: 1.0 });
        assert_eq!((g.r, g.g, g.b, g.a), (0.49, 0.44, 0.33, 1.0));
    }

    /// The axis is cut where the windows are, and the long periods have the
    /// little room they need.
    #[test]
    fn the_long_periods_are_compressed_and_the_axis_has_no_gaps() {
        // Every window answered: nine hours to one, one to a row's 512
        // seconds, and 512 seconds down.
        let all = stretches(7.0, 32768);
        assert_eq!(all.len(), 3);
        assert_eq!((all[0].long, all[0].short), (32768.0, 4096.0));
        assert_eq!((all[1].long, all[1].short), (4096.0, 512.0));
        assert_eq!((all[2].long, all[2].short), (512.0, 7.0));
        assert_eq!(all[0].left, 0.0);
        assert_eq!(all[2].right, 1.0);
        assert!(all.windows(2).all(|p| p[0].right == p[1].left));
        assert!((all[2].right - all[2].left - 0.76).abs() < 1e-6);
        // Until a longer window has answered, the axis is one stretch:
        // the row's own.
        let first = stretches(4.0, 512);
        assert_eq!(first.len(), 1);
        assert_eq!((first[0].long, first[0].short, first[0].left, first[0].right), (512.0, 4.0, 0.0, 1.0));
        let two = stretches(6.0, 4096);
        assert_eq!(two.len(), 2);
        assert_eq!((two[0].long, two[0].short), (4096.0, 512.0));
        assert!((two[0].right - STRETCH_MIDDLE).abs() < 1e-6);

        // The ends of the axis are the ends of the panel, a cut is where
        // two stretches meet, and what is off the axis has no place.
        assert_eq!(place(&all, 32768.0), Some(0.0));
        assert_eq!(place(&all, 7.0), Some(1.0));
        assert_eq!(place(&all, 4096.0), Some(STRETCH_LONG));
        assert!((place(&all, 512.0).unwrap() - (STRETCH_LONG + STRETCH_MIDDLE)).abs() < 1e-6);
        assert_eq!(place(&all, 40000.0), None);
        assert_eq!(place(&all, 6.9), None);
        // The longer is the further left, all the way across.
        let mut last = -1.0f32;
        let mut period = 32768.0f64;
        while period >= 7.0 {
            let x = place(&all, period).unwrap();
            assert!(x >= last, "{} s is left of a longer period", period);
            last = x;
            period /= 1.07;
        }
        // Half way between two ends, by the logarithm: the period whose
        // square is their product.
        let mid = place(&all, (512.0f64 * 7.0).sqrt()).unwrap();
        assert!((mid - (0.24 + 0.38)).abs() < 1e-4, "{}", mid);
    }

    /// The table under the panel is the trend by tier, in CPM, a column a
    /// tier, and a dash where there is nothing yet.
    #[test]
    fn the_table_is_the_trend_by_tier() {
        let by = vec![
            analysis::TierTrend { seconds: 2.0, reach: 8.0, newest: Some(0.5), mean: Some(0.4), high: Some(0.6), low: Some(0.2) },
            analysis::TierTrend { seconds: 1.0, reach: 4.0, newest: None, mean: None, high: None, low: None },
        ];
        assert_eq!(trend_table_head(&by), "trend          2s     1s");
        let rows = trend_table_rows(&by);
        assert_eq!(rows[0], "now          30.0      -");
        assert_eq!(rows[1], "average      24.0      -");
        assert_eq!(rows[2], "high         36.0      -");
        assert_eq!(rows[3], "low          12.0      -");
    }

    /// The period axis ends at the longest window that has a spectrum, and
    /// not at one that is nine hours from its first.
    #[test]
    fn the_axis_reaches_as_far_as_has_been_measured() {
        let layer = |window, n| Layer { window, rel: vec![1.0; n], luck: 1.0 };
        assert_eq!(ladder_ends(&[layer(512, 0), layer(4096, 0), layer(32768, 0)]), (512, 512));
        assert_eq!(ladder_ends(&[layer(512, 9), layer(4096, 0), layer(32768, 0)]), (512, 512));
        assert_eq!(ladder_ends(&[layer(512, 9), layer(4096, 9), layer(32768, 0)]), (512, 4096));
        assert_eq!(ladder_ends(&[layer(512, 9), layer(4096, 9), layer(32768, 9)]), (512, 32768));
    }

    /// Half a screen beside another window is 626 wide, and the key is one
    /// line in it: the countdown and the date are what give way.
    #[test]
    fn the_key_keeps_its_line_and_the_rest_gives_way() {
        let wide = foot_for(1258.0, Some(64), 12);
        assert_eq!((wide.stamp, wide.countdown, wide.grouped), ("%Y-%m-%d %H:%M:%S", true, true));
        let half = foot_for(626.0 - 22.0, Some(64), 12);
        assert_eq!((half.stamp, half.countdown, half.grouped), ("%H:%M:%S", false, true));
        let narrow = foot_for(500.0, Some(64), 12);
        assert_eq!((narrow.stamp, narrow.countdown, narrow.grouped), ("", false, true));
        let quarter = foot_for(373.0 - 22.0, Some(64), 12);
        assert_eq!((quarter.stamp, quarter.countdown, quarter.grouped), ("", false, false));
        // Before the first key there is nothing to make room for.
        let none = foot_for(373.0 - 22.0, None, 21);
        assert!(none.countdown && !none.stamp.is_empty());
        assert_eq!(phase_note(0.0, 2), "\u{b7} interleave 0.00s (0%)");
    }

    /// The dial band grows by a row of numbers for every five tubes, so nine
    /// counters cannot push their readings onto the cascade's captions.
    #[test]
    fn the_dial_band_makes_room_for_the_readings_beside_it() {
        assert_eq!(cluster_h(1, 1.0), CLUSTER_H, "one tube needs no grid at all");
        assert!(cluster_h(9, 1.0) > cluster_h(2, 1.0));
        assert_eq!(cluster_h(9, 1.0), CLUSTER_H + 24.0, "nine is two rows of five");
        // The faces grow with the window; the rows of per-tube readings are
        // text beside them and do not.
        assert_eq!(cluster_h(9, 2.0), CLUSTER_H * 2.0 + 24.0);
    }

    /// THE READING DOES NOT WAIT FOR THE SECOND AFTER IT. This used to close
    /// a second only when the FIRST SAMPLE OF THE NEXT ONE arrived, so the
    /// needle was always showing a second that had already finished -- and
    /// with several tubes it was whichever tube happened to tick over first
    /// that ended the wait, which is a delay that grows with the rig.
    #[test]
    fn a_second_is_readable_as_soon_as_it_has_gone_by() {
        let mut r = Recent::default();
        // Two tubes, interleaved half a second apart, five counts each.
        r.push(100.0, 5);
        r.push(100.5, 5);
        // The moment that second is behind us -- no sample from the next one
        // has arrived, and none is needed.
        assert_eq!(r.rate(101.0, 1.0), Some(300.0), "five a second is 300 CPM");
    }

    /// THE DIVISOR IS THE SAMPLES, NOT THE SPAN TIMES THE TUBES. A tube that
    /// has stopped answering must not read as the room having gone quiet:
    /// what is left is fewer measurements of the same number, not a lower
    /// number.
    #[test]
    fn a_tube_dropping_out_is_not_the_room_going_quiet() {
        let mut both = Recent::default();
        let mut alone = Recent::default();
        for i in 0..3 {
            let t = 100.0 + i as f64;
            both.push(t, 5);
            both.push(t + 0.5, 5);
            alone.push(t, 5);
        }
        // Same room, one tube or two: the same answer, from half the
        // evidence. Dividing by span * tubes would have called the second one
        // 150 CPM -- the room halved, because an instrument was unplugged.
        assert_eq!(both.rate(103.0, NEEDLE_SPAN), Some(300.0));
        assert_eq!(alone.rate(103.0, NEEDLE_SPAN), Some(300.0));
    }

    /// ARRIVAL ORDER IS NOT QUITE TIME ORDER. The tubes are read on separate
    /// threads, so a sample stamped a little earlier can be delivered a
    /// little later. Scanning back to the first sample outside the window
    /// would stop at the inversion and throw away everything before it --
    /// which, for a one-second window holding two samples, is the reading.
    #[test]
    fn a_sample_delivered_out_of_order_is_still_in_its_window() {
        let mut r = Recent::default();
        // Tube B's 9.95 lands after tube A's 10.00, as it can.
        r.push(10.00, 4);
        r.push(9.95, 6);
        // Both are inside the second ending at 10.4, and both count.
        assert_eq!(r.rate(10.4, 1.0), Some(300.0), "5 a second across two tubes");
        // And the window's edge is still the time, not the position: half a
        // second back from 10.4 excludes the 9.95 and keeps the 10.00,
        // whatever order they arrived in.
        assert_eq!(r.rate(10.4, 0.45), Some(240.0), "only the 10.00 sample");
        // The newest is the newest, whichever arrived last.
        assert_eq!(r.newest(), Some(10.00));
    }

    /// Nothing heard in the window is None, which the dial holds, and never
    /// zero, which the dial would draw as a counter reading nothing.
    #[test]
    fn a_window_with_no_arrivals_in_it_says_so() {
        let mut r = Recent::default();
        assert_eq!(r.rate(100.0, 1.0), None, "before anything at all");
        r.push(100.0, 7);
        assert_eq!(r.rate(100.5, 1.0), Some(420.0));
        // Long after, with the sample outside the window.
        assert_eq!(r.rate(120.0, 1.0), None);
        // And the half-minute pointer still has it.
        assert_eq!(r.rate(120.0, POINTER_SPAN), Some(420.0));
    }

    /// THE NEEDLE LEANS BOTH WAYS, and further one way than the other: out
    /// fast so a source passing under the tube is not smoothed away, back
    /// slower so one Poisson lump does not read as a spike.
    #[test]
    fn the_needle_moves_out_faster_than_it_settles_back() {
        // It starts where the reading is. Attaching to a service that has
        // been up since breakfast must not sweep the needle off the stop.
        let mut n = Ballistic::new(0.25, 0.9);
        assert_eq!(n.at(), None, "a needle that has read nothing says so");
        assert_eq!(n.push(200.0, 0.08), 200.0);
        assert_eq!(n.at(), Some(200.0));

        // A step up, and the same step back down, over the same time.
        let mut up = Ballistic::new(0.25, 0.9);
        up.push(100.0, 0.08);
        let mut down = Ballistic::new(0.25, 0.9);
        down.push(200.0, 0.08);
        let rose = up.push(200.0, 0.25) - 100.0;
        let fell = 200.0 - down.push(100.0, 0.25);
        assert!(rose > fell * 2.0, "rose {} fell {}", rose, fell);

        // It arrives, rather than creeping forever: a needle that never
        // reaches the reading is a needle that cannot be read off.
        let mut n = Ballistic::new(0.25, 0.9);
        n.push(0.0, 0.08);
        for _ in 0..200 {
            n.push(120.0, 0.08);
        }
        assert!((n.at().unwrap() - 120.0).abs() < 0.01, "{:?}", n.at());
    }

    /// A STEADY READING SENDS NOTHING. Twelve messages a second is twelve
    /// full re-renders of the panel on the software renderer this usually
    /// runs on, and the ordinary case is a needle that has settled.
    #[test]
    fn the_meters_only_travel_when_the_needle_has_moved() {
        let settled = Meters { needle: Some(34.0), live: Some(30.0), ..Meters::default() };
        assert!(!settled.worth_sending(&settled));
        let nudged = Meters { needle: Some(34.02), ..settled };
        assert!(!nudged.worth_sending(&settled), "a hundredth of a CPM is not a frame");
        let moved = Meters { needle: Some(35.0), ..settled };
        assert!(moved.worth_sending(&settled));
        // A reading appearing or going away is always worth drawing.
        let gone = Meters { needle: None, ..settled };
        assert!(gone.worth_sending(&settled));
        // So is the range, which moves in steps of its own.
        let ranged = Meters { range30: Some((10.0, 90.0)), ..settled };
        assert!(ranged.worth_sending(&settled));
    }

    /// THE CLUSTER GROWS INTO A WIDE WINDOW AND NEVER SHRINKS BELOW ITS
    /// MINIMUM. The small-window layout is the one measured against a
    /// 560x400 tile, and nothing about making a maximised window look right
    /// may make that worse.
    #[test]
    fn the_dials_grow_with_the_glass_and_never_below_their_minimum() {
        let at = |w: f32, h: f32| dial_scale(iced::Size::new(w, h), 2, 0);
        // The tile this was laid out for: unchanged, exactly 1.
        assert_eq!(at(560.0, 400.0), 1.0);
        // The default window is not a tile, it is a window somebody opened,
        // and it has room to spare in both directions.
        let default = at(760.0, 900.0);
        assert!(default > 1.0 && default <= DIAL_MAX_SCALE, "{}", default);
        // A maximised window on this desk has room, and uses it.
        assert!(at(1262.0, 756.0) > 1.3, "{}", at(1262.0, 756.0));
        // But never past the point where a dial stops being an instrument.
        assert_eq!(at(6000.0, 4000.0), DIAL_MAX_SCALE);
        // A window that is wide and SHORT is still short: the charts do not
        // give up their height to a pair of dials.
        assert_eq!(at(3000.0, 400.0), 1.0, "height is a budget too");
        // And one that is tall and narrow is still narrow.
        assert_eq!(at(560.0, 4000.0), 1.0);
    }

    /// THE SCALE DOES NOT MOVE, WHICH IS THE WHOLE FIX. It used to be chosen
    /// from a list by a function of the current reading with no memory, so a
    /// value sitting near a boundary flipped the entire face back and forth
    /// several times a minute. `dial_fraction` now takes one argument, and
    /// there is no second one left to change.
    #[test]
    fn the_decades_land_where_the_face_is_marked() {
        let at = |v: f64| (dial_fraction(v) * 1000.0).round() / 1000.0;
        // Three decades: 3, 30, 300, 3000 at nought, a third, two thirds, full.
        assert_eq!(at(3.0), 0.0);
        assert_eq!(at(30.0), 0.333);
        assert_eq!(at(300.0), 0.667);
        assert_eq!(at(3000.0), 1.0);
        // A reading either side of a band floor moves the needle a little and
        // moves nothing else: there is no range left to re-pick.
        let (a, b) = (dial_fraction(239.0), dial_fraction(241.0));
        assert!((a - b).abs() < 0.01, "{} vs {}", a, b);
    }

    /// A needle never runs past either end, whatever it is handed.
    #[test]
    fn a_needle_stays_on_its_face() {
        assert_eq!(dial_fraction(0.0), 0.0, "nothing at all pegs at the bottom");
        assert_eq!(dial_fraction(-5.0), 0.0);
        assert_eq!(dial_fraction(1.0), 0.0, "under the floor is the floor");
        assert_eq!(dial_fraction(99999.0), 1.0, "a pegged needle stops");
        // Monotonic across the whole span, which is what makes an angle
        // comparable to another angle.
        let mut last = -1.0;
        for v in [3.0, 10.0, 30.0, 120.0, 240.0, 600.0, 1500.0, 3000.0] {
            let f = dial_fraction(v);
            assert!(f > last, "{} did not advance the needle", v);
            last = f;
        }
    }

    /// THE TICKS AND THE COLOURS ARE THE SAME STATEMENT TWICE. Every band
    /// floor the panel names is a mark on the face, and every one of them is
    /// on the face rather than off the end of it.
    #[test]
    fn every_named_band_has_a_place_on_the_scale() {
        for b in Band::all() {
            let f = dial_fraction(b.floor());
            assert!(
                (0.0..=1.0).contains(&f),
                "{} at {} is off the face",
                b.name(),
                b.floor()
            );
        }
        // Attenuated is the bottom stop, deadly is well up the face and not
        // against the top -- there is room to see a source climb past it.
        assert_eq!(dial_fraction(Band::Attenuated.floor()), 0.0);
        let deadly = dial_fraction(Band::Deadly.floor());
        assert!((0.6..0.9).contains(&deadly), "deadly sits at {}", deadly);
    }

    // ---- the cascade's scale ------------------------------------------

    /// A strip of 240 bars at a room's ordinary one-second counts, with the
    /// November spike in it: one bar at 306 counts a second.
    fn a_strip_with_a_spike() -> Vec<f64> {
        let mut v: Vec<f64> = (0..240).map(|i| [0.0, 1.0, 0.0, 2.0, 1.0, 3.0][i % 6]).collect();
        v[200] = 306.0;
        v
    }

    #[test]
    fn a_held_top_rises_at_once_and_sinks_in_proportion() {
        assert_eq!(sink(2.0, 9.0, 1.0, PEAK_TAU), 9.0);
        assert_eq!(sink(0.0, 3.0, 1.0, PEAK_TAU), 3.0);
        // One time constant closes 1 - 1/e of the RATIO, whatever the size
        // of the fall: from a thousand to ten as from ten to a tenth.
        let big = sink(1000.0, 10.0, PEAK_TAU, PEAK_TAU);
        let small = sink(10.0, 0.1, PEAK_TAU, PEAK_TAU);
        let want = (-1.0f64).exp();
        assert!(((big / 10.0).ln() / (100.0f64).ln() - want).abs() < 1e-9, "{}", big);
        assert!(((small / 0.1).ln() / (100.0f64).ln() - want).abs() < 1e-9, "{}", small);
        // And never under where it is going.
        let mut h = 1000.0;
        for _ in 0..600 {
            h = sink(h, 2.0, 1.0, PEAK_TAU);
            assert!(h >= 2.0);
        }
        assert!(h < 2.0 * SETTLED);
    }

    #[test]
    fn the_robust_top_leaves_out_a_burst_and_not_a_source_carried_past() {
        let v = a_strip_with_a_spike();
        let top = robust_top(&v);
        assert!((3.0..=5.0).contains(&top), "robust top {}", top);
        assert!(clipped(306.0, top) && !clipped(3.0, top));
        // Three seconds of it, as on 18 November, are a burst: left out.
        let mut three = v.clone();
        three[201] = 290.0;
        three[202] = 280.0;
        assert!(robust_top(&three) <= 5.0, "{}", robust_top(&three));
        // Eight seconds of a source carried past the tube are not, and set
        // the top.
        let mut eight = v.clone();
        for b in &mut eight[200..208] {
            *b = 280.0;
        }
        assert!(robust_top(&eight) > 280.0);
        // Four bars of a burst on a strip only sixty bars full -- the first
        // minutes of a window -- are left out all the same.
        let mut young: Vec<f64> = v[..60].to_vec();
        young[50..54].copy_from_slice(&[306.0, 290.0, 150.0, 75.0]);
        assert!(robust_top(&young) <= 5.0, "{}", robust_top(&young));
        // A quiet room clips nothing of its own: twenty counts a minute,
        // one-second bars mostly nought or one, and a dozen seconds of two
        // or three -- luck, not bursts -- all stand under the top.
        let mut room: Vec<f64> = (0..240).map(|i| [0.0, 0.0, 1.0][i % 3]).collect();
        for k in 0..12 {
            room[k * 17] = if k % 3 == 0 { 3.0 } else { 2.0 };
        }
        let top = robust_top(&room);
        assert!(room.iter().all(|v| !clipped(*v, top)), "top {} clips the room", top);
        // ...and the burst put into it is still left out.
        room[230] = 118.0;
        assert!(clipped(118.0, robust_top(&room)) && !clipped(3.0, robust_top(&room)));
        // Too few bars to leave any out of: the tallest, as the hold.
        assert_eq!(robust_top(&[2.0, 306.0, 1.0]), 306.0);
        assert_eq!(robust_top(&[]), SCALE_FLOOR);
    }

    #[test]
    fn the_bands_are_the_dials_marks_in_counts_a_second() {
        assert_eq!(band_top(0.2), 0.5); // 12 CPM: under the 30 mark
        assert_eq!(band_top(0.5), 0.5); // 30 CPM is the mark itself
        assert_eq!(band_top(0.6), 5.0); // 36 CPM: up to 300
        assert_eq!(band_top(49.0), 50.0); // 2940 CPM: 3000, the dial's top
        assert_eq!(band_top(60.0), 500.0); // 3600: past the dial, a decade on
        assert_eq!(band_top(0.0), 0.5);
    }

    #[test]
    fn each_mode_draws_the_spike_as_it_says_it_will() {
        let v = a_strip_with_a_spike();
        let quiet: Vec<f64> = v.iter().map(|x| x.min(3.0)).collect();
        let new = |m| Scale::new(m, Mapping::Linear, Ink::Loudest);

        // HOLD: the spike is the top, and it takes its time going.
        let mut hold = new(ScaleMode::Hold);
        hold.step(&v, 1.0);
        assert_eq!(hold.top, 306.0);
        hold.step(&quiet, 1.0);
        assert!(hold.top > 250.0 && hold.settling());
        for _ in 0..300 {
            hold.step(&quiet, 1.0);
        }
        assert!(!hold.settling() && hold.top < 3.0 * SETTLED, "{}", hold.top);

        // ROBUST: the spike is over the top from the first second.
        let mut robust = new(ScaleMode::Robust);
        robust.step(&v, 1.0);
        assert!(robust.top < 10.0 && clipped(306.0, robust.top));
        assert!(!robust.settling());

        // BANDS: a mark, and the one over the robust top.
        let mut bands = new(ScaleMode::Bands);
        bands.step(&v, 1.0);
        assert_eq!(bands.top, 5.0); // 300 CPM
        assert!(clipped(306.0, bands.top));

        // FIT: exactly the tallest, now, and nothing held.
        let mut fit = new(ScaleMode::Fit);
        fit.step(&v, 1.0);
        assert_eq!(fit.top, 306.0);
        fit.step(&quiet, 1.0);
        assert_eq!(fit.top, 3.0);
        assert!(!fit.settling());

        // LOCK: what was on the glass when the key went down, whatever comes.
        let mut lock = new(ScaleMode::Fit);
        lock.step(&quiet, 1.0);
        lock.turn();
        assert_eq!(lock.mode, ScaleMode::Lock);
        lock.step(&v, 1.0);
        assert_eq!(lock.top, 3.0);
        assert!(clipped(306.0, lock.top) && !lock.settling());
    }

    #[test]
    fn a_new_mode_starts_from_the_top_on_the_glass() {
        let v = a_strip_with_a_spike();
        let mut sc = Scale::new(ScaleMode::Hold, Mapping::Linear, Ink::Loudest);
        sc.step(&v, 1.0);
        sc.turn();
        assert_eq!(sc.mode, ScaleMode::Robust);
        // No jump on the keypress: the next step sinks from 306, not from
        // the robust top, and says it is settling.
        sc.step(&v, 1.0);
        assert!(sc.top > 250.0 && sc.settling(), "{}", sc.top);
        let mut m = ScaleMode::Hold;
        let mut seen = Vec::new();
        for _ in 0..5 {
            seen.push(m.name());
            assert_eq!(ScaleMode::parse(m.name()), Some(m));
            m = m.next();
        }
        assert_eq!(m, ScaleMode::Hold);
        assert_eq!(seen, ["hold", "robust", "bands", "fit", "lock"]);
        assert_eq!(ScaleMode::parse("Robust"), Some(ScaleMode::Robust));
        assert_eq!(ScaleMode::parse("tall"), None);
    }

    #[test]
    fn symlog_is_straight_through_nought_and_a_logarithm_over_the_knee() {
        let (top, knee) = (306.0, 0.25);
        for m in [Mapping::Linear, Mapping::Symlog] {
            assert_eq!(lift(0.0, top, m, knee), 0.0);
            assert_eq!(lift(top, top, m, knee), 1.0);
            assert_eq!(lift(2.0 * top, top, m, knee), 1.0);
            for v in [0.01, 0.25, 1.0, 3.0, 30.0, 300.0] {
                let back = unlift(lift(v, top, m, knee), top, m, knee);
                assert!((back - v).abs() < 1e-9 * v.max(1.0), "{:?} {} -> {}", m, v, back);
            }
        }
        // Under the knee it is as near linear as makes no difference...
        let a = lift(0.01, top, Mapping::Symlog, knee);
        let b = lift(0.02, top, Mapping::Symlog, knee);
        assert!((b / a - 2.0).abs() < 0.01, "{}", b / a);
        // ...and over it each decade has the same height.
        let d1 = lift(30.0, top, Mapping::Symlog, knee) - lift(3.0, top, Mapping::Symlog, knee);
        let d2 = lift(300.0, top, Mapping::Symlog, knee) - lift(30.0, top, Mapping::Symlog, knee);
        assert!((d1 - d2).abs() < 0.01, "{} {}", d1, d2);
        // A background second is a bar you can see under the spike's top on
        // symlog, and a pixel or two on linear.
        assert!(lift(1.0, top, Mapping::Symlog, knee) > 0.25);
        assert!(lift(1.0, top, Mapping::Linear, knee) < 0.01);
    }

    #[test]
    fn the_ticks_are_round_on_linear_and_the_dials_marks_on_symlog() {
        let cpm = |t: Vec<f64>| t.iter().map(|v| (v * 60.0).round() as i64).collect::<Vec<_>>();
        assert_eq!(cpm(strip_ticks(5.0, Mapping::Linear, 0.25)), [100, 200, 300]);
        // 3 CPM is a fortieth of the way up under a spike's top, too near
        // the floor for its words, and left out.
        assert_eq!(cpm(strip_ticks(306.0, Mapping::Symlog, 0.25)), [30, 300, 3000]);
        assert_eq!(cpm(strip_ticks(5.0, Mapping::Symlog, 0.25)), [30, 300]);
        // In a quieter room the knee is lower, the decades under it get
        // their height, and 3 CPM is far enough up to be named.
        assert_eq!(cpm(strip_ticks(5.0, Mapping::Symlog, 0.05)), [3, 30, 300]);
        // Ticks crowded together are thinned so their words fit.
        let t = strip_ticks(306.0, Mapping::Symlog, 0.25);
        for w in t.windows(2) {
            let gap = lift(w[1], 306.0, Mapping::Symlog, 0.25)
                - lift(w[0], 306.0, Mapping::Symlog, 0.25);
            assert!(gap >= 0.12, "{:?}", t);
        }
        assert_eq!(
            knee_of(&[(3.0, Some(40.0), None), (30.0, Some(14.0), None), (300.0, None, None)]),
            14.0 / 60.0
        );
        assert_eq!(knee_of(&[]), 1.0 / 60.0);
        assert_eq!(cpm_words(306.677), "18401");
        assert_eq!(cpm_words(5.0), "300");
        assert_eq!(cpm_words(3162.0), "189720");
        assert_eq!(cpm_words(0.05), "3");
    }

    #[test]
    fn a_ticks_words_are_across_its_line() {
        // The layer's share of a strip whose floor is `r - 2` and whose top
        // is `-(ROW_H - 3)`, in the share's own pixels.
        let (r, l) = (300.0f32, TICK_WORDS_H);
        let over = (ROW_H - 3.0) as f64;
        for f in [0.06, 0.25, 0.5, 0.75, 0.9] {
            let (a, b) = tick_portions(f, r, l);
            let top = (a as f64 / (a + b) as f64) * (r - l) as f64;
            let middle = top + l as f64 / 2.0;
            let line = (r as f64 - 2.0) - f * (r as f64 - 2.0 + over);
            assert!((middle - line).abs() < 1.0, "f {}: words at {} for a line at {}", f, middle, line);
        }
        // A tick under the captions has its words at the head of the share.
        assert_eq!(tick_portions(1.0, r, l).0, 1);
    }
}
