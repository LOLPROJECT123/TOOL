# Plan usage from Claude Code

TOOL can show how much of your Claude plan's windows is used, as Claude Code
itself reports it. It is **off** until you turn it on, and TOOL works the same
without it.

## How it works

Claude Code has a status line: a command you name in its settings, which gets a
JSON description of the session on its input. You add TOOL's forwarder
(`harnessd usage-forward`) there. It keeps only the percent used and the reset
time of the 5-hour window, the 7-day window and the spend limit, and writes
them to one small file in TOOL's data folder. Everything else in that JSON
(folders, session and transcript names, cost, texts) is dropped at once and is
not written or logged anywhere.

The forwarder opens no connection, database or log, prints nothing, ends after
200 ms at the latest and always exits with 0. TOOL contacts no vendor, so this
also works with Local Only on. TOOL never opens, reads or changes `~/.claude`
or any sign-in.

## Setting it up

1. Turn it on (`PUT /api/plan-usage` with `{"enabled": true}`).
2. Add the line yourself. The answer of `/api/plan-usage` has it under `setup`:
   - no status line yet: add `setup.block` to `~/.claude/settings.json`;
   - you have one: add `setup.own_script_line` to your own script, where
     `input` holds the JSON it read. Your script and its output stay as they
     are.
3. Figures appear after the first reply of a session. Claude Code sends them
   only for plans that have these windows, and some organisations switch custom
   status lines off; then nothing shows.

If `HARNESS_DATA_DIR` is set, the shown command names that folder.

On Windows without Git Bash, Claude Code runs the command with PowerShell,
which needs `& ` in front of a path with a space. Where TOOL runs from a
mounted AppImage, the path changes at each start, so the line stops working
after a restart. `setup.notes` says when either applies.

Turning it off deletes the file; you can then remove the line.

## What is shown

"Claude Code plan: 5-hour window 42% used, resets 14:05. Reported by Claude
Code at 13:22."

- Every figure is an **estimate** from the source `reported by a local
  program`, never exact. A percent never becomes tokens or money, is in no
  total and decides nothing.
- The time shown is when Claude Code handed the figure over, not when the
  vendor measured it. A reading older than 10 minutes by that time is marked
  stale.
- A session that has been idle can hand over old figures again. While a window
  runs, TOOL keeps the figure with the later reset time, and at the same reset
  time the higher percent; reset times within a minute of each other count as
  the same. So a limit raised or reset early in mid-window shows late, at the
  old reset time. Switching off and on again clears a figure that is stuck, for
  example "over the limit" after a raised spend limit.
- Above 100% the text says "over the limit". A negative figure or one above
  1000 is unknown.
- After its reset time a window is **unknown**, never 0%.
- A report that leaves a window out does not erase that window's last value.

Only the owner can ask or switch; agents, helpers and phone approval tokens get
403.

## Routes

| Route | What it does |
| --- | --- |
| `GET /api/plan-usage` | The switch, the figures and the line to add. |
| `PUT /api/plan-usage` | `{"enabled": true}` or `false`. |

The answer:

```json
{
  "enabled": true,
  "available": true,
  "source": "reported by a local program",
  "label": "Reported by Claude Code",
  "reported_at": "2026-12-24T13:22:00Z",
  "age_seconds": 60,
  "stale": false,
  "note": "Reported by Claude Code at 13:22.",
  "windows": [
    {
      "window": "five_hour",
      "name": "5-hour window",
      "used": { "kind": "estimated", "value": 42.0, "source": "reported by a local program",
                "measured_at": "2026-12-24T13:22:00Z", "unit": "percent" },
      "resets_at": { "kind": "estimated", "value": 1798121100.0, "source": "reported by a local program",
                     "measured_at": "2026-12-24T13:22:00Z", "unit": "unix_seconds" },
      "stale": false,
      "text": "Claude Code plan: 5-hour window 42% used, resets 14:05. Reported by Claude Code at 13:22."
    }
  ],
  "setup": { "settings_file": "~/.claude/settings.json", "block": "...",
             "own_script_line": "...", "notes": [], "terms": ["..."] }
}
```

`windows` always has `five_hour`, `seven_day` and `spend_limit`; an unknown one
has `"kind": "unknown"` and no number.

`available` is false when TOOL has no data folder of its own; then it cannot be
turned on and `setup` is null.

In the [usage meter](usage-meter.md), while this is on and a reading is not
stale, the `claude` plan slot holds the 5-hour percent and reset time, and a
`windows` list with every window that is known. Otherwise the slot is unknown.

## On the page

The desktop page has a card **Plan usage reported by Claude Code**, under the
usage report.
It has the switch, each window with the sentence above (an old one is greyed,
with its age) and, while it is on, the setup: it asks whether you already have a
status line and shows the block or the one line with a Copy button. TOOL only
shows them; you paste them yourself. It says when the figures were read. The card reads when it opens, when you
press **Refresh** and after a change, not on a timer. Only the owner sees it.

## Terms

The status line is a documented feature of Claude Code; read
<https://code.claude.com/docs/en/statusline> and
<https://code.claude.com/docs/en/legal-and-compliance> for your plan's terms.
