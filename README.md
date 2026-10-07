# mon

System usage monitor for this box: a background logger plus a TUI styled like a terminal from 2077.
Charts render as kitty-protocol images (works inside herdr); everything falls back to text cells.

```
mon                 open the TUI
mon install         install + start the logger (systemd user service)
mon status          logger state, database size, all-time peaks
mon scan [--store]  disk-usage scan of every real filesystem
```

Flags: `--gfx auto|kitty|text`, `--cell 16x32` (pixel size of a terminal cell, for terminals
that don't report it — herdr doesn't, so the default 14x28 is assumed).

## Data

`~/.local/share/mon/mon.db` (SQLite), bounded by rollup tiers — roughly 30 MB at steady state:

| tier | resolution | kept |
|------|-----------|------|
| s1   | 1 s       | 3 h  |
| m1   | 1 min     | 8 d  |
| m15  | 15 min    | 95 d |
| h1   | 1 h       | 2 y  |
| d1   | 1 day     | 20 y |

Every row keeps the average and the peak of each metric plus the top CPU and memory process at the
time. All-time records and per-app peaks live in their own tables. The logger runs a nice'd disk
scan every hour; scans are kept hourly for 48 h, then one per day for 90 days.

Per-core history for the heatmap is shared through `/run/user/$UID/mon-cores.bin` (tmpfs).

## Keys

`1-7` tabs · `[ ]` zoom timeframe · `← →` pan · `L` back to live · `y` auto/fixed y-axis ·
`G` kitty/text charts · `?` help · `q` quit. Processes: `/` filter, `g` group, `c m p n w a` sort,
`K` SIGTERM, `X` SIGKILL. Disk: `⏎` open, `⌫` up, `m` next mount, `R` rescan.

Mouse: click anything, hover a chart for a synced crosshair across all charts, drag a chart to pan,
wheel over a chart to zoom.
