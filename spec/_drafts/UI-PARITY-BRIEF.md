# Brief: make the GPUI app look like the TS app

Owner's words: "UI looks nothing like LearnHarness, study LearnHarness UI and make GPUI use the
same one." The target is **visual parity**: same layout, sizes, fonts, colors, labels, spacing
and states as the TS app, screen by screen.

## Read first

1. `AGENTS.md` (rules; `learnharness/` is READ-ONLY; never build Rust locally, only on the
   Codespace via `scripts/remote`, run unsandboxed with a long timeout).
2. `spec/06-ui-design.md` §2.0–2.4 (shell, home, new session, session view, sidebar), §2.6
   (settings), §2.10–2.11 (components, cross-cutting), §3.5 (theme mapping, fonts).
3. **The reference screenshots** (TS app on the golden data, 1440×900):
   `.scratch/ts-screens/*.png` locally; the same files are on the Codespace in `/tmp/ts-screens/`.
   Key ones: `home.png`, `new-teach.png`, `new-practice.png`, `teach-0.png`,
   `teach-up00..39.png` (whole teaching transcript, bottom to top), `practice-0..4.png`,
   `practice-up*.png`, `pending-{quiz,probe,recall,explain,ask}.png` (question dock),
   `settings-0..8.png`, `sidebar-menu.png`. Ignore the black "N" circle bottom-left (Next.js dev
   badge) and the "Compiling" pill.
4. TS sources (the oracle) for exact classes, sizes and strings: `learnharness/app/globals.css`
   (tokens, type ladder 11/12.5/14/16/20/25/32px, radii 4/8/12/16), `components/sidebar.tsx`,
   `chat.tsx`, `composer.tsx`, `question-dock.tsx` and the question parts it uses,
   `answered-card.tsx`, `confidence-rail.tsx`, `stats-bar.tsx`, `model-picker-pill.tsx`,
   `ai-elements/reasoning.tsx`, `thinking-block.tsx`, `phase-divider.tsx`, `practice-cards.tsx`,
   `plan-block.tsx`, `home.tsx`, `minimal-home.tsx`, `new-session.tsx`, `settings/*`,
   `lh-mark.tsx`.

## What already exists (use it, don't rewrite the backend)

- `crates/lh-app` (yours from before): GPUI + gpui-kit 0.12 app over `lh_server::App`.
- New in `lh-server` for you:
  - `App::appearance() -> Appearance` with the active theme (built-in or the user's
    `<data>/themes/<id>.json`) **after overrides**: `colors: ThemeColors` (12 hex strings:
    background, surface, border, text, text_muted, accent, bold, italic, code, error, success,
    warning), `mode`, `font_family` (reading font; `None` = Source Sans 3), `prose_font_size`,
    `session_name_serif`, `compact_session_list`, `heading_weight`, `transcript_max_rem`,
    `expand_agent_thinking`, `expand_user_thinking`.
  - `lh_core::themes::hover_surface(&colors, mode)` = the TS `--accent` hover surface.
  - `SessionView.phase`: `"probe" | "plan" | "teach"` (top-bar chip PROBING / PLANNING /
    TEACHING; practice shows the dumbbell + PRACTICE).
  - `ChatSummary.{pending_question, pending_problem, busy}` for the sidebar meta line, and
    `lh_core::time::time_ago(iso, now)` = TS `timeAgo`.
- Test with a custom dark theme too (e.g. background #141118, surface
  #201c27, border #443e52, text #e8e2f0, textMuted #a89fb8, accent #d3bbfc …) and reading
  font "Arial"). The golden data uses the Default theme. Both must render correctly.

## Work

1. **Theme + fonts.** Map the 12 colors onto `gpui_kit` `Theme` exactly as spec 06 §3.5 says
   (note `--primary` = text, `--accent` = hover surface, `--ring`/`--lh-accent` = accent), plus
   an `LhTheme` global for the extra inks (bold/italic/code, line-strong, success/warning/error).
   Apply at startup before the first frame and again when settings change. Bundle fonts in the
   binary and register them: **JetBrains Mono** (chrome, all labels, buttons, meta lines),
   **Source Sans 3** (prose and the composer text), **CMU Serif Bold** (`learnharness/public/fonts/cmunbx.ttf`
   → copy into `crates/lh-app/assets/fonts/`; session titles). Download JetBrains Mono and
   Source Sans 3 TTFs from their official GitHub releases (OFL) into the same folder with their
   license files. Use the TS type ladder and 4px spacing grid; no gpui-kit default sizes where
   the TS has its own.
2. **Shell + sidebar** (288px): LH mark top-left + collapse toggle; `+ TEACHING`, `+ PRACTICE`
   rows (mono, uppercase, muted, hover); `SESSIONS` label + search field (filters titles) +
   add-folder icon (inert for now); segmented `TEACHING | PRACTICE | ALL` filter; session rows
   (title in prose font, meta line in mono xs: "Waiting for input · {ago}" / "Problem waiting ·
   {ago}" / "Working…" / "{ago}"; practice dumbbell icon at the far right; active row = hover
   surface; right-click menu Rename / Delete; no per-row delete button); bottom
   `BACKGROUND AGENTS` header (empty) and `SETTINGS` row.
3. **Home** (no chat selected): TS graph-mode chrome without a graph yet: the empty state from
   `home.png` ("Knowledge graph / Start a session to begin learning. / Attach your material…"),
   top-right `Chains` and `Extract files…` pills (inert, tooltip "Not ported yet"), bottom
   composer blob with placeholder "What do you want to learn?" / practice "What do you want to
   practice?", and the stats row: `TEACH | PRACTICE` segmented, `Dictate` bar (inert), model
   pill, thinking pill. Enter starts a session (teach or practice per the switch).
4. **New session** (`+ TEACHING` / `+ PRACTICE`): `new-teach.png` / `new-practice.png`:
   centered "New session" + description, same dock.
5. **Session view**: top bar 60px with the session title in CMU Serif (TS `text-3xl`,
   truncated with …), right side PLAN chip (only when a plan exists; opening it can show the
   plan nodes list), phase chip (PROBING / PLANNING / TEACHING, mono xs uppercase muted, no
   color) or the PRACTICE tag. Transcript column per spec §2.3: user rows are a full-width
   card band with a left rail and a `YOU` label (no bubbles, no right alignment); assistant
   prose in the reading font at 16px/1.5 with markdown; `AGENT’S THINKING ⌄` disclosure
   (collapsed by default; `expand_agent_thinking`); learner thinking `YOUR THINKING ⌃` band
   (open by default, italic, 50% ink); answered question cards as in the screenshots (✓/✗,
   correct option highlighted, confidence, Why disclosure, explanation); practice PROBLEM card,
   MODEL SOLUTION card; notices like "Context compacted" centered muted mono; tool rows as
   quiet artifact cards (e.g. `FIGURE AGENT / Dispatched…`) or omitted where TS shows nothing;
   errors as the bordered destructive box "Something went wrong: …" + Retry.
6. **Dock** (bottom, `max-w 46rem`, `rounded-2xl border bg-card shadow`), with the 96px
   gradient above it: composer (placeholder "Ask, answer, or steer the lesson…", practice
   "Ask anything, or press Enter for the next one.", paperclip (inert) and the 40px send button
   with the ↵ icon; practice shows the green `NEXT PROBLEM →` button), and below it the stats
   row (left: context/cost text if known, else nothing; Dictate (inert); model pill; thinking
   pill). When a question is pending, the dock **becomes the question card** exactly like
   `pending-*.png`: kind label (PROBE / PREDICTION / QUIZ / RECALL / EXPLAIN / ASK), question,
   muted instruction line, lettered option rows (A/B/C/D circles), dashed `I don't know` row,
   `CONFIDENCE` slider with 50% default and value at the right (graded questions only),
   `YOUR THINKING` textarea with "Why this answer? Whatever comes to mind." and
   "↵ submits · ⇧↵ newline" hint, `Submit answer` button. Free-text questions (recall/explain)
   get the answer textarea. Ask (ungraded) shows options without grading UI.
   "Add a provider key" pill above the dock when no key is saved (opens Settings → Providers).
7. **Settings** as the TS modal (`settings-0..8.png`): serif "Settings" title, left nav
   (Providers, Agent, Appearance, Graph, Keyboard, General, Core plugins, Community plugins)
   with mono labels and icons. Make **Providers** (API keys) and **Agent** (model slots) work
   with the existing API; show the others as their headers with "Not ported yet".
8. **Screenshot harness for Rust** so you can compare, and so the owner can later: add flags to
   `learnharness` (lh-app): `--open <chat_id>`, `--new teach|practice`, `--settings`, and
   `--size WxH`. Add `scripts/rs-screens` that, on the Codespace, runs the release or debug app
   under `Xvfb :99 -screen 0 1440x900x24` with `LH_DATA_DIR=/tmp/tsdata` (golden data + pending
   chats; already there; recreate with `scripts/ts-pending-chats.py` if missing) and captures
   `import -window root` shots with the **same names** as the TS set (home, new-teach,
   new-practice, teach-0, practice-0, pending-*, settings-0) into `/tmp/rs-screens/`, then pull
   them to `.scratch/rs-screens/` (`scripts/remote --pull`). **Iterate**: look at each Rust shot
   next to its TS twin and fix differences until they match closely.

## Rules

- Inert controls (features not ported: graph, chains, extract files, dictation, attachments,
  folders, background agents) keep their TS look but do nothing; give them the tooltip
  "Not ported yet". Never fake data.
- Keep `cargo test -p lh-app` passing and `learnharness --smoke` working. Don't change
  `lh-core`, `lh-store`, `lh-agent` or `lh-server` behavior; if you need a small additional
  read-only accessor in `lh-server`, add it with a doc comment and say so.
- No local cargo builds. Codespace only. Don't touch `learnharness/`. Don't commit.

## Report

What you built, the final side-by-side shot list (paths of the Rust shots), what still
differs from TS and why, and any `lh-server` additions.
