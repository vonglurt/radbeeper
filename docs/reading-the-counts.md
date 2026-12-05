<!-- SPDX-License-Identifier: MIT — Copyright (c) 2026 Paul Richeson -->

# The counts

[← The drum spectrogram, read as a landscape](reading-the-drum-as-a-landscape.md) · [↑ Reading the window](reading-the-window.md) · [The random line →](reading-the-random-line.md)

**The strip of bars under the drum: a second a bar at the right, and half
a day of history to the left.**

![the pointer over a bar](screenshots/gui-drum-hover.png)

**One bar per second at the right**, with older counts packed into longer
bars to the left. Each panel to the left holds twice as long in a bar,
doubling out to 1024 seconds a bar: eleven panels, half a day of history in
one row, at one-second resolution where it matters.

**Each panel is captioned** with how much time a bar holds and how far the
panel reaches (`4s/bar · 84s`). The `F` at a boundary marks where a finer
panel hands over to a coarser one: a spike that crosses it is drawn half as
wide on the far side. The seam is shown on purpose, because a reader who
has noticed it once never misreads a spike's width again.

**The line over the bars is the trend**: each bar taken with the four either
side of it, weighted by the seconds they cover. A bar at background is two
or three counts and the eye follows the tallest; the line is what the eye
should follow instead.

**Point at a bar** and a circle marks the trend there, with when the bar
was, how long it is, and the trend's and the bar's own rate in CPM.

The bars are coloured by the same bands as the dials, so a bar over 120 CPM
is advisory-coloured wherever it is in the strip.

## The scale: `s` and `l`

**Words in the strip's top-left corner** say how it is scaled: the mode,
whether the bars are linear or symlog, and the top in CPM, as in `hold ·
lin · top 180 CPM`. The faint lines across the strip are ticks, with their
CPM at the right edge. The scale never changes how it works by itself: only
a key does that, and the corner always says which way it is working.

**`s` turns the mode**, through five:

| Mode | The top is | Good for |
|---|---|---|
| `hold` | the tallest bar, at once, then sinking over half a minute | the default: a strip that stands still at background |
| `robust` | a little over the tallest bar that is not far above the rest -- up to four bars more than four times the fifth tallest are left out -- held the same way | a burst of a few seconds that would otherwise flatten everything else; a source carried past for longer still sets the top |
| `bands` | the robust top, rounded up to 30, 300 or 3000 CPM | reading the strip against the dial's marks |
| `fit` | the tallest bar this second, not held | a quick look, knowing it will jump |
| `lock` | what it was when you pressed `s` | holding two stretches to one scale |

**A bar taller than the top** is drawn to the top with an orange caret on
it, and the tallest one's value is written over it in CPM, with how many
others are over: `▲ 18401 CPM, 3 over`. Nothing is hidden by a scale that
leaves a spike out; it is only kept from squashing the rest.

**`settling`** in the corner, and a dashed line along the strip's top, mean
a held top is still coming down after something tall has gone by. While it
says that, bars that grow are the scale coming down, not the room getting
louder. A held top now comes down by the same fraction each second, so a
fall from thousands takes no longer to reach the room than a fall from tens.

**`l` turns the bars between linear and symlog.** Linear is the default: a
bar twice as tall counted twice as much. Symlog keeps a quiet second and a
spike on one strip: it is straight through nought and up to the room's own
level, and logarithmic above it, so 30, 300 and 3000 CPM are evenly spaced
and a second that counted nothing is still at nought. Its ticks are the
dial's marks.

`--scale robust` (or any mode) and `--symlog` open the window that way.

---

[← The drum spectrogram, read as a landscape](reading-the-drum-as-a-landscape.md) · [↑ Reading the window](reading-the-window.md) · [The random line →](reading-the-random-line.md)
