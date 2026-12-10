# 06 — UI design: every screen, component and interaction, mapped to GPUI

## 1. Scope

This section is the contract for the whole frontend and its GPUI replacement:

- Routes and app shell: `app/layout.tsx`, `app/page.tsx`, `app/chat/new/page.tsx`,
  `app/chat/[id]/page.tsx`, `app/settings/page.tsx`, `app/plugins/[pluginId]/[viewId]/page.tsx`.
- Every screen: home (graph and minimal), new-session draft, teaching and practice
  session views, settings dialog (every tab and row), knowledge-graph canvas,
  chains browser, notes import, activity dock, side-thread floating/docked window,
  all dialogs, menus, popovers and overlays.
- Every component group in `components/**` (~42k lines): composer and thinking
  fields, dictation, question/problem docks and cards, citation chips, plan view,
  artifacts, Markdown rendering, graph canvas, dialogs/interaction layers, plugin
  surfaces (`components/settings/**`, `components/artifacts/**`,
  `components/ai-elements/**`, `components/ui/**` included).
- Desktop chrome in `electron/**`: window frame, traffic lights / title-bar
  overlay, zoom ladder, appearance sync, native menus, attachment picking,
  drag-and-drop of local paths.
- `lib/**` UI-relevant limits (`notes-import-limits.ts`, `svg-image-source.ts`,
  `bounded-form-data.ts`, `utils.ts`).
- Cross-cutting contracts: `docs/keyboard.md`, `docs/dialog-overlay-contract.md`,
  `docs/themes.md`, `app/globals.css` (the skin), zoom, light/dark, fonts,
  animation, scroll stick-to-bottom and the dock fold machine.
- Rendering needs and how GPUI does each: streaming Markdown, code highlighting,
  math, Mermaid plans/diagrams, SVG, images, PDFs, the knowledge graph,
  interactive HTML demos and plugin UIs.
- Proposed GPUI app structure: views/entities, state ownership, live-turn event
  ingestion, theming, keyboard/action mapping.

Left to other sections: on-disk formats, settings record and ports (01);
agents/tools/prompts and how Pi is driven in-process (02, 07); turn lifecycle,
HTTP API and SSE wire formats in full (03) — this section only fixes what the UI
**consumes** from them; graph extraction/store (04); plugin host API, plugin
contracts and theme-file storage (05) — this section covers their **surfaces**;
process model and packaging (07); test strategy (08).

Reference stack (verified in `learnharness/package.json`, version 0.8.0):
Next.js 16.4.6, React 19.2.8, Electron 44.9.3, `streamdown` 2.5.0,
`@streamdown/code` 1.1.1 (shiki 3.23.0), `@streamdown/math` 1.0.2 + `katex`
0.18.2, `temml` 0.14.0, `pele` 1.13.0 (Mermaid→SVG), `@xyflow/react` 12.11.3 is a
dependency but the shipped graph is a hand-rolled Canvas 2D renderer — do not
port xyflow. Also: `motion` 13.1.1, `use-stick-to-bottom` 1.1.6, `radix-ui`
1.6.7, `d3-force`/`d3-zoom`/`d3-shape`, `dagre-d3-es` 7.0.14, `pdfjs-dist` 6.3.289, `cmdk` 1.1.1, `@rive-app/react-webgl2`
4.32.1 (present in `package.json:39` only; verified zero imports or UI usages
anywhere in `app/`, `components/`, `src/`, or `electron/` — do not port).

How to read §2: it is the must-not-regress list. Numbers are exact values from
code/docs. `path:line` cites are given where they pin a contract.

---

## 2. Current behavior inventory

### 2.0 App shell, routes, provider nesting

- Root layout (`app/layout.tsx:1-58`) server-renders theme class + color
  variables on `<html>` from the settings record (no wrong-theme first frame;
  `connection()` forces per-request read). Fonts: JetBrains Mono
  (`--font-jetbrains`), Source Sans 3 (`--font-sans3`), both `latin`, via
  `next/font/google`; titles use bundled CMU Serif `@font-face lh-cmu`
  (`/fonts/cmunbx.ttf`, weight 700, `app/globals.css`).
- Provider nesting, outside-in (`app/layout.tsx`): `ServerEventsProvider` →
  `PluginsProvider` → `AppearanceProvider` → `SidebarProvider` →
  `ActivityProvider` → `AppShell` (sidebar + content + `KeyboardShortcuts` +
  `PluginWidgets` + `StartupMessage`); `UpdateBanner` is a sibling outside all.
  GPUI equivalent must preserve this layering order semantically (§3.4).
- Routes:
  - `/` home. Server reads `slotsConfigured(record.models)` and resolved
    `graph.rendering`; both `force-dynamic` (`app/page.tsx`).
  - `/chat/new?mode=practice|teach` — sessionless draft; **no record exists
    until first send**; send creates the chat (title = first message) and
    redirects to `/chat/<id>?prompt=…` (`app/chat/new/page.tsx`,
    `components/new-session.tsx`).
  - `/chat/[id]?prompt=` — teaching/practice session. Server passes native
    `chat.messages`, memory-only `turnFailure`, `initiallyInFlight`,
    `initiallyCompacting`, `slotsConfigured` (`app/chat/[id]/page.tsx`).
  - `/settings` — **redirects to `/chat/new`**; settings is a modal-only dialog
    (`app/settings/page.tsx`).
  - `/plugins/<pluginId>/<viewId>` — plugin-provided full-page view
    (`components/plugin-view.tsx`).
- Global shell state that survives navigation: sidebar open preference
  (`localStorage lh:sidebar-open`, default open), settings write-order
  authority, activity feed, appearance, server-events hub, plugin window owner
  (`window.__lhPluginWindow`, StrictMode-safe lease), interaction-layer stack.

### 2.1 Home screen (`components/home.tsx`, `components/minimal-home.tsx`)

Two modes, chosen server-side per navigation by `graph.rendering`:

| | Graph rendering ON (default true) | OFF |
|---|---|---|
| Main view | `GraphView` canvas, full-bleed edge-to-edge under floating chrome | `MinimalHome`: centered quiet counts |
| Chrome surviving | folder-filter slot (top-left), top-right graph chrome, cost pill, pipeline pills | top-right column: Chains button + Import Notes + cost pill |
| Absent | — | node search, render-settings gear, canvas |

- Layout (graph mode): drag-mask strip `h-13` (52px) first in DOM; canvas
  `absolute inset-0`; floating header (sidebar toggle + folder-filter portal
  slot) `px-3 py-2`; bottom composer blob `max-w-[46rem] px-4 pb-5`, no gradient.
- Composer blob: `rounded-2xl border bg-card p-1.5 shadow-lg`; `PathInput`
  placeholder "What do you want to learn?" / practice "What do you want to
  practice?"; `AttachesFilesButton`; 40px `rounded-[10px]` send button
  (`CornerDownLeft`, `aria-label="Start session"`, disabled when empty and no
  dictation, or busy). Enter (no Shift) sends; Esc cancels dictation only.
- Teach/Practice switch lives in the stats-bar leading slot: segmented
  `Teach | Practice` (practice has dumbbell icon), `text-[11px]` uppercase.
- Pick bar above composer (`ComposerActions` + `NodePickerControl`): shown when
  picks > 0 OR mode is practice. Label "Pick nodes" (dashed border) or
  "N node(s) selected" + separate "Clear". Picks ride session creation as
  `graphContext` in **either** mode; only practice sends consume them as its
  opening material (home state is lifted, chain table controlled).
- Setup gating on send: finish dictation first (ref-mirror read), then if
  unconfigured or zero-keys → open `SetupDialog` with draft preserved (Save
  never sends); if the Strong selection is unavailable in catalog →
  `openModelPicker()` (Settings Agent slot menu path), no session created.
  Creation failure → `OPENING_PROMPT_FAILURE` line, draft intact, starter
  reuses an already-created session on unchanged retry (`SessionStarter`).
- `MinimalHome` summary (`minimal-home.tsx:48-81`): own-line counts, muted
  `text-sm`: propositions, chains, blank line, teaching sessions, practice
  sessions, blank line, imported notes (count only). Empty state adds
  "Start a session to begin learning. / Attach your material with the
  paperclip or drag and drop." Fetches `/api/graph`, `/api/graph/costs`,
  `/api/chats`; refetches on `lh:graph-revision`; notes import `onFinish`
  refetches.
- Home dictation: primary target is the topic field; run end focuses it
  (falling edge); Tab field-cycle chain = the topic input alone.

### 2.2 New-session draft (`components/new-session.tsx`)

- Chrome-less creation surface (owner round 11): **no TopBar, no title**.
  Drag mask `h-13` first; floating sidebar toggle only; empty state centered:
  title "New session"/"New practice session", description teach: "The teacher
  will open by probing what you already know."; practice: "Pick nodes from
  your knowledge graph, describe what you want to practice, or bring your own
  problem."
- Same bottom blob geometry as chat (`DOCK = mx-auto w-full max-w-[46rem] px-4`),
  `h-24` gradient band above `pb-4` block in the draft (chat uses `pb-5`).
- Uses shared `Composer` (placeholder same as home), `StatsBar turns=[]`
  (left side renders nothing pre-chat; right side binds **Strong slot** —
  picking here changes the new-session default, written via
  `PUT /api/settings/models`), `DictationBar`.
- Pick overlay: `ChainTableOverlay` hosted **inside the content column**
  (`SurfaceRegion`, absolute inset-0 of the column — never over sidebar or
  traffic lights); lazy graph fetch on first open, then cached; controlled
  selection → `DraftPick[] {id,name,statement}`; picks ride the create POST
  (practice only) as graph context marker.
- Send contract: `startDraftSession` POSTs create, stashes opening prompt
  (`sessionStorage` via `opening-prompt.ts`), redirects; `/chat/[id]` delivers
  it as turn 1 through the `initialPromptOwed` gate (no user/assistant message
  yet — a graph-context marker as message[0] must not swallow the send).

### 2.3 Session view — teaching and practice (`components/chat.tsx`, 3081 lines)

This is the largest surface. Structure, outside-in:

1. `TopBar` (60px, §2.11 Electron) with: clickable serif title (rename, below),
   flex spacer, Plan chip (only when a plan tree exists), coverage ring
   (teaching only; hidden in practice), phase chip or Practice tag, plugin
   top-bar actions.
2. `SessionFind` bar (hidden until Mod+F).
3. Scroller (`Conversation`, §2.11 scroll) containing `ConversationContent`
   (`flex flex-col gap-8 p-4` base; session overrides `gap-0 p-0`, inner column
   `lh-transcript-column mx-auto w-full px-6 flex flex-col gap-4 pt-4`).
   Optional transcript cap: `--lh-transcript-max` (46–120rem, step 2; unset =
   Full/no cap; column max = cap + 1rem).
4. `DockOverlay` — absolute sibling overlay at bottom (never in flow), plus a
   flow spacer (`dockReserve`, initial 208px) so at-rest content clears it.
5. Session-scoped focuses (`SurfaceRegion`): mermaid/figure overlay, plan
   popup, selection toolbar, citation comment popover; side-thread panel/popover;
   admin dialogs (`AbortTurnDialog`, `SetupDialog`) mount at page level.

**Top bar details**

- Title: `font-title text-3xl tracking-tight`, click → rename mode (all
  selected; Enter/blur commits `PUT /api/chats/:id {title}` trimmed, empty =
  discard; Esc discards and claims; rename disables the bar's drag region;
  mousedown outside input commits). Hint tooltip "Rename session (F2)".
  `lh:chat-renamed` window event patches header + sidebar instantly.
- Plan chip: rounded-full border pill, waypoints icon + "Plan", `aria-expanded`;
  open state = accent bg.
- Phase chip (`phase-divider.tsx`): label-only, non-interactive text
  Probing/Planning/Teaching, `text-xs` uppercase muted; practice replaces it
  with dumbbell + "Practice". **No phase colors** (retired) — motion carries
  working state.
- Coverage ring (`extraction-coverage.tsx`): r=6 in 16px viewBox; fill =
  uncoveredTokens / extractionChunkTokens (resolved budget, default 4096);
  pulses while running; click → detail popover with exact numbers; vanishes
  when graph extraction off; hidden entirely in practice sessions.
- Plugin top-bar actions: measured fit, overflow into "More plugin actions"
  ellipsis menu (36px trigger) (`plugin-chrome.tsx:104-212`).

**Transcript rows** (in render order; `chat.tsx` ~1770-2050)

- Empty (no messages, not busy): `ConversationEmptyState` "New session" /
  "The teacher will open by probing what you already know."
- Subagent steer messages (`isSubagentSteer`): no bubble — `SubagentSteerCard`
  full-width artifact (§2.10 artifacts).
- Probe→teach handoff marker: `PhaseDivider phase=plan` (dotted rules + chip).
- Data-only marker messages hoisted as cards, never bubbles: graph-context
  (collapsed dashed card, "Graph context · N propositions · M chains",
  expandable), compaction moment ("Context compacted", inert text),
  compaction cut ("History compacted · Nk tok" dotted divider, inert),
  practice-thinking (`ThinkingCard`), practice-next (centered mono caps
  "→ Next problem"), plugin-problem submission.
- User text rows: **document style, no bubble, no right alignment** — full-width
  card-color band, left rail `border-l-[calc(3ch-14px)]` muted/30, band padding
  `py-1 pl-[14px] pr-4`, "You" label (mono-xs uppercase), prose text plain
  (no math pipeline on learner text), `PathText` file-path chips,
  `SubmittedImages` below.
- Assistant messages: `Message` wrapper `max-w-[95%]` overridden to full width
  in session; parts in order:
  - `step-start`: side-entry (speech-bubble) button anchor + `Separator my-3`
    hairline, except the teach seam replaces it with `PhaseDivider phase=teach`
    (exactly one divider; step-level via `teachStepIndex`).
  - `text`: `MessageResponse` (Markdown, §2.10); `streaming` only for the
    active part (`activeMarkdownPartId`); source anchor id for citation jumps.
  - `reasoning`: `Reasoning` disclosure (below).
  - `data-plan-block`: `PlanBlock` frozen snapshot (§2.10 plan).
  - question tools (`quiz|probe|ask_user_question|explain|recall`):
    output-available → `AnsweredCard`; pending/streaming → nothing inline
    (dock owns it); malformed (current saved batch, not busy) →
    `MalformedQuestion` dashed card + "Retry question" (disabled while another
    question pending or compacting; reason line "Answer or discard the
    remaining question first.").
  - `tool-*` errors (except exact "Operation aborted"): centered SystemLine
    "Retrying…".
  - other `tool-*`: `ToolPartRenderer` (artifact registry / plugin renderer).
  - plugin problem/question parts: `ProblemCard`/`PluginQuestionPart`.
- Older rows carry `data-older-transcript-row` (`content-visibility:auto`,
  `contain-intrinsic-block-size:auto 800px`).
- Working placeholders (mutually exclusive by construction):
  - submitted/turnInFlight → `PendingTurnIndicator`: braille spinner + Shimmer
    "THINKING…" (or "EVALUATING…" while plugin grading/processing awaits POST ack).
  - compacting → spinner + "COMPACTING CONTEXT…".
  - opening-prompt failure → destructive text line.
  - error banner: bordered destructive box "Something went wrong: {message}" +
    "Retry" button (`retry-failed-turn`) only when `retryable` (ready/error,
    not busy/compacting/plugin-owned, ends in failed turn). Retry sends
    `{type:"retry"}` with no composer text and retires the draft fallback
    synchronously (`retryFailedResponse`).
- Arrival: hash navigation (`#message-<id>`) scrolls target near top with
  16px offset in every scrollable ancestor, releases stick-to-bottom, flashes
  `lh-source-highlight` (accent bg + 1px border, radius 4px) for **2000ms**
  (`session-navigation.tsx`).

**Reasoning / thinking disclosures** (`ai-elements/reasoning.tsx`,
`thinking-block.tsx`, `disclosure-store.ts`, `settings.ts:405-411`)

- Three kinds: `userThinking` ("Your thinking", expandByDefault **true**),
  `why` ("Why explanations", false), `agentThinking` ("Agent thinking", false).
  Defaults are factory settings, overridable in Appearance → Start expanded.
- One store per kind: per-block click toggles one; Mod+T / Mod+Y / unbound
  agent-thinking action toggles **all** blocks of the kind (mounted now or
  later), page-load only (reload returns to setting); a changed Appearance
  setting replaces the keyboard set for that kind.
- Agent reasoning rows: mono-xs uppercase label "AGENT'S THINKING" (streaming:
  braille spinner h-3 + Shimmer "Thinking..."), chevron rotates 180° when open,
  content `text-sm` muted Markdown; never auto-opens on stream; auto-close once
  1000ms after streaming ends **only if** the kind is not globally open.
- User thinking rows (`ThinkingBlock`): rail + band geometry identical to user
  text rows (3ch inset, 14px gap, `py-1`, `pr-4`, `bg-card` unless in-card);
  expanded body is 15px italic at 50% foreground; never collapsible-by-scroll,
  disclosure only. Pointer click blurs the toggle (focus hygiene, §2.11).
- Why explanations live inside `AnsweredCard` (predict/explain reveals), same
  disclosure store.

**AnsweredCard** (`answered-card.tsx`, 346 lines)

- Quiz: graded — ✓/✗ glyph marks (`GlyphMark`, baked Zapf-Dingbats outlines),
  correct answers highlighted, explanation behind Why disclosure, confidence
  shown as static `ConfidenceRail` (no disc) + value. Ask: ungraded record,
  never grading marks. Explain: reveals learner answer + committed correct
  answer + explanation, **no verdict chips** (model grades next turn).
- Adaptive layout re-solved from a stand-in of the question card (§2.10
  question layout) the first time the card nears the screen; stays full
  transcript width, answer column keeps question-card width.

**DockOverlay** (`chat.tsx:2407-3080`, `dock-height.ts`, `dock-morph.ts`,
`dock-switch.ts`) — the persistent bottom shell. Port the machine, not just looks:

- Shell: `rounded-2xl border bg-card shadow-lg overflow-hidden`; sits in
  `DOCK = mx-auto w-full max-w-[46rem] px-4` inside block `pb-5`, under a
  `h-24` (96px) gradient (`from-background via-background/85 to-transparent`).
  Reserve reported = block height + 96. Reserve **grows immediately, never
  shrinks while a question/problem owns the dock**; composer mode may shrink.
- Contents swap by `mode`: `chat` (composer) | `question:<key>` |
  `plugin-question:<occurrence>` | unreadable-plugin | `practice:<id>` |
  plugin-problem. One keyed subtree; dock-variant content animates
  `dock-variant-in` 120ms `cubic-bezier(0.2,0.8,0.2,1)` (fade + translateY 6px→0)
  on variant change, except the initial mode mounts without it.
- Height morph (WAAPI privately owned): 120ms same easing, epsilon 1px; only
  variant changes animate (typing growth same key never animates); an opening
  morph may retarget mid-flight preserving original document-timeline end;
  width morph (adaptive layout) same duration/easing, animates only between
  painted widths. Fold content crossfade on expand toggle: 160ms WAAPI
  opacity/translateY(6px).
- Height budget (`dockHeightBudget`): available = columnHeight − 32;
  viewport/shell/question caps derived; if question cap ≤ its chrome (padding+
  borders, or chrome + ~3 lines minimum content, `MIN_VISIBLE_LINES=3`) the
  **whole content scrolls instead** (`--dock-max-h: none`, viewport overflow
  auto) — stats/toolbar never inside the scrolling viewport; shell shadow kept
  by overflow visible in normal layouts. Fallback cap `55dvh` (question),
  `40vh` (practice statement) before measurement.
- Fold machine (position, not velocity): constants `COLLAPSE_DIST=96`,
  `EXPAND_DIST=16`, geometry/growth mute **400ms**, intent suppress **2000ms**.
  Expanded: fold only if distance > 96 AND stick-to-bottom says not at bottom
  AND no expand intent AND no mute (resize/growth stamps; growth while pending
  = dock stretching → mute). Collapsed: expand at distance < 16 (+scroll to
  bottom), except teach checks behind reveal stay collapsed until opened.
- Arrival states (decided during render, no stale-open frame):
  - Teach check (`requiresReveal`: teach-phase `check` quiz, or plugin teach
    check): arrives **collapsed behind reveal invitation** (`expanded=false,
    revealed=false`); reading-thinking field mounts above it and owns dictation
    while unrevealed; Enter (plain focus, or inside reading field) finishes
    dictation then expands+reveals.
  - Following a question (`wasQuestion`): arrives **open + revealed**.
  - Probe/other questions: open iff at bottom at arrival
    (`probeArrivalExpanded`), else collapsed bar; at-bottom arrival suppresses
    fold during reveal scroll.
- Wheel over dock forwards to transcript only at internal scroller edges
  (`forwardDockWheel`; line mode ×16, page mode × clientHeight).
- Scrollbar inset: overlay right edge inset by measured native scrollbar width
  so it never paints over the scroller's bar (0 on overlay-scrollbar platforms).
- Plan marginalia: while a native/plugin question owns the band and a plan
  exists, bare `PlanDiagram` in right flank (`left: 50% + dockW/2 + 16px`,
  `bottom-5 top-0`), no container; fades+blurs (`duration-300`) when folded or
  flank < `MARGIN_MIN_W=220`; click → plan popup. `MARGIN_GAP=16`.
- Above shell, in order: setup CTA slot, sync-failed alert ("Could not sync
  the saved session." + Retry syncing) when reconciliation failed, queued
  steers, reading-thinking field (teach checks only), shell, `StatsBar`,
  scroll-to-bottom disc anchored above block (`bottom-full mb-2`, rides morphs).
- Dock keys are surface-owned via the interaction-layer eligibility check;
  covered scopes never receive them (§2.11).

**StatsBar** (`stats-bar.tsx`, 214 lines) — row beneath shell, never morphs:

- Left (session views only): click opens detail popover — context
  `formatContextMeasurement` ("{used} / {limit}", numerator "?" when null,
  usage-only without catalog limit), session cost (missing = "—", never fake
  zero; subscription/CLI/custom not priced as $0), cache hit rate row, per-turn
  list (`max-h-56` scroll). Pre-chat views render no left side.
- Middle: dictation slot (full free width).
- Right: model pill + thinking pill (`ModelControl`, §2.10). Pills bind:
  with chatId → session settings (`GET/PUT /api/chats/:id/settings`); without →
  Strong slot (`GET /api/settings`, `PUT /api/settings/models`). Unpicked
  reads "—". Menus open **up** (`w-[22rem]` model, `w-44` thinking), search +
  clamped arrow-walk + Enter pick (§2.10 menus). Mod+K opens model selector;
  Shift+Tab cycles thinking level (first supported in default order per model
  on fresh pick; explicit pick always rides and server clamps).

**Session send/admission gates** (UI-visible): `sendAllowed = !pluginOwnsDock
&& reconciliation==="ready" && !pending && !activeProblem && !compacting &&
!submissionRunner.occupied`. Composer action follows state (§2.10 composer).
Busy = local stream || turnInFlight || reconciliation ≠ ready.

### 2.4 Sidebar, folders, activity dock (`components/sidebar.tsx` 1217 lines)

- Inline, not a drawer: no backdrop, no focus theft; width **288px (w-72)**,
  slide via `width/margin/opacity duration-200` gated on mount (no load flash).
  Open default true, persisted `lh:sidebar-open` ("1"/"0").
- Narrow behavior (Electron only): below **928px** (`SIDEBAR_AUTOCLOSE` =
  640 window floor + 288 sidebar; mirrored in `electron/main.cjs`) rendered =
  pref && !narrow; auto-close never touches pref; opening while narrow stores
  pref open=1 and asks shell to widen window to 928 (top-left fixed).
  Plain browser: no suppression.
- Toggle button: always mounted, slot animates lockstep (open: `w-0 -mr-3`
  opacity 0; closed: `w-9`), icon `size-4` both directions.
- Wordmark band: `lh-drag` + traffic-light gutter (§2.11); LH mark link to `/`
  (36px hit, hint "Home (⌘G)"), close toggle at edge.
- Plugin sidebar actions lead the core buttons when present; grid becomes
  2-column at total count ≥ 6 (`plugin-chrome.tsx`): `max-h-[10.25rem]` scroll,
  hidden scrollbars. Core rows: "+ Teaching" (→ `/chat/new`), "+ Practice"
  (→ `/chat/new?mode=practice`), `text-xs` uppercase muted, hover accent.
- Sessions header row: "Sessions" label, search input (`h-6`, placeholder
  "Search…", fuzzy subsequence over titles within tree), "+ Add folder" button
  (only when organization loaded). Search owns the walk: ↑/↓ wrap, Enter opens
  walked row or first match then blurs (query retained), Esc leaves field
  (claimed, query retained), editing resets walk. Mod+Shift+F opens sidebar +
  focuses search (unless a modal/popup is topmost).
- Kind filter band (persisted `lh:session-kind-filter`, default All):
  segmented Teaching | Practice | All, `text-[11px]`, active accent.
- Tree: folders from shared source organization; rows `py-2` normal or compact
  `h-8` (Appearance compactSessionList; compact hides meta line, name font
  mono-sm vs prose-size). Indent law (`sidebar-folders.tsx`): level step 18px,
  paddingLeft = 12 + depth×18 (folder rows −4 chevron inset), rail at chevron
  center, rules inset to parent rail; folder thread line `top-[23px]`.
  Open folders remembered per device (`lh:sidebar-open-folders` JSON array);
  searching shows all open (per-query folds never persist).
- Session row: optional braille spinner (only teach turn in flight /
  compacting), title (truncate), meta line (non-compact): "Compacting context ·
  {ago}" | "Waiting for input · {ago}" | practice "Problem waiting · {ago}" |
  busy "Working…" (no ago) | else `timeAgo` ("just now", "5m ago", "3h ago",
  "2d ago", <7d else ISO `YYYY-MM-DD`); practice dumbbell far-right `size-3.5`;
  active accent bg; keyboard-walked `bg-accent/60` + inset ring (distinct).
  Message count intentionally not shown.
- Rename row: borderless input exactly at title x, select-all on entry,
  Enter/blur commits (trim; empty discards), Esc discards+claims; same density.
- Context menus (right-click, `MenuShell` down, `w-52`):
  - Session: Rename / Export as Markdown… (anchor download
    `/api/chats/:id/markdown`) / Delete… then hairline + coverage block
    (teaching sessions only): uncovered vs budget, last folded, last error,
    manual Extract button (409 benign).
  - Folder: Rename / New subfolder / Delete (empty-only delete is immediate;
    with sessions → confirm dialog, notes move to parent/top level).
- Drag & drop organization: rows draggable (not while renaming/editing);
  payload `application/x-learnharness-source` JSON `{kind,id}`; floating
  preview (icon+name, `max-w-72`, offset −12,−12, grab offset 12,12); targets:
  folder row, row inside folder (=its folder), empty area below list (= root,
  `min-h-16`); invalid folder moves (into own descendant) drop-effect none.
  Sidebar is **outside** the file drop zone (files dropped there never navigate).
- Create folder: inline row (Enter create / Esc cancel / blur commits same as
  source names); creating clears search and focuses new folder; failure line
  with Dismiss (`sidebar-folder-error`).
- List states: "Loading…" / "No sessions match." / "No sessions yet."
  Scrolling via `OverlayScrollArea` (§2.11).
- `ActivitySection` pinned above Settings entry, always rendered (empty =
  header alone): "BACKGROUND AGENTS" + total inferred cost when populated;
  list `max-h-[40dvh]` scroll. Blob row: kind icon (research/demo/visual/pdf/
  plugin/extraction-waypoints), title + activity-or-kind label, cost
  (`planCostLabel`, "—" when null), elapsed (`45s`/`3m 04s`/`1h 12m`, 1s tick
  only while populated); always-visible End button (Square, `size-3`) —
  pending locks, failed shows "Abort failed — try again", 404/409 = already
  gone (refresh silently), other failures stay failed. Click row toggles inline
  detail: activity text, Cost, Context used/limit or "—", Model, Steps,
  "Open session →" when verified session. Refusals render as info lines
  ("needs model setup" / "needs a provider key"), never errors. Feed:
  `GET /api/activity` on mount, 250ms trailing debounce on
  activity-changed/jobs-changed, immediate on resync/visibility-visible;
  failed fetch keeps last feed. Teaching turns are **not** in this dock.
- Settings entry: bottom-pinned quiet row ("Settings", gear `size-3`), opens
  singleton dialog; also Mod+, and Electron menu (buffered until subscribed).

### 2.5 Knowledge graph: canvas, chrome, chains browser, notes import

**Canvas** (`graph-canvas.ts` 1761 lines + `graph-view.tsx` 1751 lines)

- One Canvas 2D, one rAF loop with dirty flag; draw order hull fills → hull
  strokes → edges → nodes → region labels → node labels → hover, all under one
  camera. Idle = **no rAF scheduled** (idle CPU zero). Theme **never** moves
  camera or restarts layout.
- Camera: d3-zoom semantics `screen = world·k + [x,y]`; scaleExtent
  **[0.02, 40]**; wheel zoom-to-cursor with eased glide (time constant
  `ZOOM_EASE_MS=45`, ~250ms/notch — wheel events accumulate target, pan/pinch
  immediate); **no dblclick zoom**; pinch supported (d3). Any camera move
  closes detail card + context menu and persists camera debounced **250ms**
  to `localStorage lh.graph.camera.v1` `{k,x,y}` (flush on unmount).
- Picking: nearest node within halo + `PICKING_PAD=10`; cursor pointer on
  node. Click vs drag threshold `CLICK_SLOP=4`px: <4 click (select/stage),
  ≥4 drags node (physics reheats only past slop) or pans camera.
  Right-click: `onContext(nodeId|null, pos)` (null closes stale menu).
- Physics: live force sim (same engine as server settle, `core/layout.ts`):
  `LIVE_ALPHA_DECAY=0.05`, `DRAG_ALPHA_TARGET=0.3`, settle alpha 0.005;
  region bitmap rebuilt every 3rd live frame (`REGION_EVERY=3`), blitted rest.
  Rest positions committed debounced **250ms** via `PUT /api/graph/positions`
  (new drag cancels). Ledger positions are the resting layout; missing nodes
  get seeded ring positions; absent ledger → one synchronous deterministic
  `incrementalLayout` fallback, frozen (no layout animation ever).
- Layers/semantics that must survive pixel-for-pixel in behavior:
  - Cluster hulls per birth source: soft layered translucent fill (dilate at
    full opacity → blur → scale, alpha applied **once**; overlaps never stack),
    dashed boundary, stable hue from cluster id (`clusterHue`),
    lightness per mode (`CLUSTER_LIGHTNESS` dark/light tables in
    `graph-canvas.ts:123`).
  - Region (cluster) labels at centroid, screen-constant size
    (`clusterLabelSize`, default 14px), wrap ≤220px screen, ≤3 lines, leading
    1.3; node labels wrap ≤170 world units at 12px reference (scaled by
    labelSize/12), gap 2.9, leading 1.3, weight 500.
  - Single global zoom gate: node labels fully visible at ratio ≤ labelZoom,
    fade across span `labelZoom × 0.5` (`LABELS_FADE_RATIO`); cluster labels
    fade in over the **same** span (alphas sum to 1); ratio = kFit/k (1 = fit).
  - Hover: constant-radius halo in node color, scale ×1.7, alpha 0.3 at disc
    edge fading out, cross-fade **180ms**, name brightens on same factor.
  - Single-premise args draw direct arrows; joint premises draw geometry
    junctions (no stored proposition). Arrowheads from `arrowLength`.
  - Colors resolved to hex from tokens at feed time: node `--primary`, edge/
    label `--muted-foreground`, hover text `--foreground`; font = body font
    stack (live typography). Palette change = redraw only.
- Data feeds are separate channels (must stay separate in GPUI): setData
  (nodes/edges/logicalEdges/impLinks/clusters/colors/font), setSettings
  (deferred via `useDeferredValue`), setVisible (search+folder filter; hidden
  drops from render/pick/hover/labels, edges drop with either endpoint, open
  card closes if filtered out), setRegionTuning, setPhysicsTuning (rebuilds
  sim in place, pins survive), setClusterLabels (label-only rename channel —
  no geometry rebuild, pending drag commit survives; null label = hull only).

**Graph chrome** (home top-right column, `absolute right-2 top-2 z-10`,
max-width `calc(100%-5.5rem)`, never wraps; search is the flexible shrinker):

- Row (z-20): folder filter (portaled top-left in home header instead, only
  when graph non-empty + organization known) → search pill (only when nodes
  exist, fades in 200ms once) → Chains pill (always) → Import Notes (always) →
  gear (only when nodes exist). Each control 36px tall, own rounded-xl
  `bg-card/85 backdrop-blur shadow-lg` container, `py-[3px] px-1`.
- Search nodes: `w-56` pill, `h-7` input, Mod+F focuses (chains overlay owns
  Mod+F while open), "No matching nodes." note grows downward (siblings pinned
  by items-start). Filter: case-insensitive name|statement substring;
  folder filter ANDs (proposition visible if any surviving source in ticked
  folder/subtree).
- Folder filter control (`graph-folder-filter.tsx`): per-device
  `lh.graph.folder-filter.v1` JSON array; deleted folders silently drop;
  popover panel with folder tree checkboxes (indeterminate parents), Clear,
  trigger label = sole folder name / "N selected" / "Folder filter";
  ↑/↓/Home/End walk when open (first ↓ first, ↑ last), Esc returns focus to
  trigger (`max-w-40` name truncate).
- Chains button: ListTree icon + "Chains", hint "Every reasoning chain".
- Cost pill below row (only when runs exist): total + per-run breakdown panel
  (`w-80`, `max-h-[60vh]` scroll, `bg-card/95 backdrop-blur`): stage rows +
  recent runs (title, time-ago, cost, subscription providers); "—" doctrine
  via `displayCostTotals` (subscription/CLI/custom never $0).
- Pipeline pills: one per running row (phase capitalized, title truncate
  `max-w-48`, elapsed seconds, spinner): refetch graph **per row disappearance**
  (per-chunk merge lands immediately, never batched to drain).
- Empty graph: centered Waypoints icon `size-10` opacity-40, "Knowledge
  graph", "Start a session to begin learning." + 12px hint "Attach your
  material with the paperclip or drag and drop." Import always available.
- Node detail card (`w-80`, `bg-card p-4 shadow-lg rounded-xl`): name (medium,
  `text-sm` rung) + statement (muted `text-xs`, leading 1.625) via static
  Markdown; "Sessions" provenance list — session titles as links
  (`propositionSessionHref`, `scroll={false}`, hash arrival §2.3) or file
  source paths as static text; "No sessions recorded." when none. Placement:
  below anchor +12px gap, flip above if it would cross bottom−8, clamp
  horizontal margin 8; hidden until placed; re-placed on ResizeObserver
  (card+container). Completely camera-move-dismissed.
- Node context menu (right-click): MenuShell down, single "Delete" →
  DeleteNodeDialog (§2.9). Outside pointerdown closes (menu-eligible check).

**Render settings panel** (gear, `w-72`, `max-h-[60vh]`, `bg-card/85
backdrop-blur`, scroll with `pr-2.5` gutter air; server-persisted
`data/render-settings.json`, load-once, saves debounced **400ms**, held until
initial GET settles, user touch wins over late GET; defaults render meanwhile).
Exact defaults/ladders/ranges: `src/core/render-settings.ts` (see §3.5 table):

- Size sliders (11-stop ladders, slider 0–100 step 10, default dead-center 50):
  Node size 2 (ladder .25–12), Edge width 1 (.1–6), Arrowhead size 2 (.25–12),
  Label size 3 (.5–16), Labels until zoom 0.5 ratio displayed "1×"
  (ladder .125,.175,.25,.35,.45,.5,.75,1,1.5,2,3; display = ratio/0.5).
- Regions: Background colors checkbox (compute off-switch, default on);
  Dilation 20 (4–120 ladder), Blur 40 (10–120), Edge alpha 0.2
  (.025–1 ladder), Bitmap resolution select {128,192,**256**,384,512};
  Cluster labels checkbox (default on, decoupled); Cluster label size 14
  (7–28 ladder). Region controls disabled+dimmed when regions off; cluster
  label size disabled when labels off.
- Physics (log sliders 0–100 step 5, defaults geometric-mean centered):
  Node repulsion −240 (range −480..−120, displayed negated), Edge attraction
  1 (0.25–4), Edge length 40 (10–160), Central pull 0.12 (0.03–0.48),
  Cluster pull 0.15 (0=off at position 0, else 0.0225–1), Friction 0.4
  (0.18–0.9), Depth anchor select Off/Vertical/Radial (default Off),
  Depth strength 0.8 (0.2–3.2, disabled when off), Depth spacing 60 (15–240),
  Base ring radius 220 (55–880, radial only).
- Sanitizer law: ladder values snap nearest (ties low), out-of-range snaps to
  ends; physics clamps; pre-`sizeUnits:"world"` files reset the four size
  fields + dilation only. (01 owns the file; UI owns these controls.)

**Chains browser** (`chain-table.tsx` 904 lines, `chain-navigation.ts`,
`tree-navigation.ts`, `tree-presentation.tsx`, `source-folder-tree.tsx`)

- Full-bleed overlay **inside** the graph/content area (absolute inset-0,
  `bg-background/80 backdrop-blur-sm`, z-rank interaction order — never a body
  portal, chrome stays reachable). Last child of its root (Electron drag-mask
  DOM-order law). Esc/X closes. Practice-picker variant: same surface in the
  content column, no sidebar-reopen in its TopBar, native-window clearance
  only; modal-ancestor variant = full-window modal with parent painted (§2.11).
- TopBar (shared, no title): "{chains} chain(s) · {nodes} node(s)" counts,
  Add-folder button (organization mode), search `w-56 h-8` "Search nodes…"
  (fuzzy over names/aliases/statements + source/folder names via ancestors),
  close X (`size-8`).
- Header row (sticky, backdrop-blur): sortable Name (grow) | Props (`w-14`
  right) | Created (`w-20` right); click toggles asc/desc (new column defaults
  name asc, others desc); small chevron on active; same comparator orders
  clusters **and** chains within; name tiebreak; unlabeled last under name sort.
- Hierarchy: Folder (depth d) → Source/Cluster (birth = conclusion's first
  provenance) → Chain → Proposition statements. All start collapsed; searching
  auto-expands (per-query folds collapsible until query changes). Indent law:
  36px per depth (`treeRowLayout`: d0 px-3, d1 pl-12, d2 pl-21, deeper
  12+depth×36), selection column 14px spacer/checkbox, guides bracketed
  checkbox-bottom→checkbox-bottom (cluster top 23px/bottom 8px; chain at +36px
  column, top 22px). Only horizontal rules: between groups + frame top/bottom.
- Rows: source row = checkbox (select source in browse mode / all its nodes in
  pick mode, indeterminate partial), disclosure, book icon, editable name
  (Enter/blur commit, Esc cancel; empty names muted in place, full counts not
  search-filtered), "notes" tag for files, props count, created date (YYYY-MM-DD).
  Chain row = chips: proposition names as faint-outlined chips (`border/70
  bg-muted/30 px-1.5 py-0.5`, 13px), premises joined by KaTeX `\land`, conclusion
  separated by `\implies` (theme-foreground, `px-1.5`; singleton = lone chip,
  "(no premises)" only in aria-label `formatChainLine` plain text).
  Proposition rows = statement Markdown directly (names never repeated).
- Practice-session sources hidden by read projection (chains + practice picker;
  folder selection excludes them; not deletion). Empty sources still listed.
- Selection bar (floating bottom-center, only when selection non-empty, never
  shifts layout): browse mode "{S} sources · {F} folders" + Clear + danger
  fence (divider + destructive Delete → DeleteSourceDialog); pick mode
  "{n} nodes → {m} chains" (derived via `chainsForSelection` — premise without
  conclusion counts as singleton) + Clear + primary "Done". Selection is a flat
  node-id set; cluster/chain checks reduce to it; folder/source entry selection
  is separate state in browse mode. Controlled (practice) vs internal otherwise.
- Keyboard (`chain-navigation.ts` + `docs/keyboard.md` Chains): Mod+F focuses
  chains search (↓ enters first result); ↑/↓ siblings only (skip expanded
  descendants, clamp ends); → expand+enter first child (folder→source→chain→
  prop), ← parent+collapse (top level collapses self); Space toggles checkbox
  (not on statement buttons/links); blank-below-tree click clears highlight
  only (never checked items), blurs table. Highlight = full-row accent/50 +
  scrollIntoView nearest (`scroll-mt-8 scroll-mb-16`). Rename inputs keep native
  arrows; menus/dialogs outrank.
- Organization editing: create folder/subfolder (inline editor, Enter commits,
  Esc cancels), rename source/folder, drag sources/folders (preview as §2.4),
  root drop zone; writes are serialized operation POSTs (`/api/graph/sources`),
  never whole-state; ack snapshot never installed (fresh GET reconciles);
  failures surface inline and keep last good directory. Directory refetched on
  open + `sources-changed`/`chats-changed`/resync; pending inventory renders
  no groups (kinds must arrive before rows).
- Read-only toward graph data except organization + the delete flow.

**Notes import** (`notes-import.tsx`, `notes-import-queue.ts`,
`lib/notes-import-limits.ts`)

- Control: "Extract files…" button (Waypoints) in graph chrome/minimal home;
  menu (Files… picker + Folder… picker in desktop; browser file input accept
  `.txt,.md,.markdown,.rst,.org,.adoc,.tex,.pdf`). Queue: **one request per
  file, max 3 in flight**, refill on completion; only pending/in-flight Files
  retained (queue does not survive reload). New pick while idle clears prior
  errors/notices and restarts sequence.
- Client gates before POST: extension list (case-insensitive); folder imports
  skip dot-prefixed entries below root (root itself importable even hidden);
  unsafe names summarized per pick ("Skipped N files with names the import
  can't use (e.g. a ':' in the name)."); unsupported summarized per pick by
  extension ("Skipped N files that aren't text, Markdown, or PDF (…)").
  Limits: **25 MiB/file**, 25 MiB aggregate bytes/request, **26 MiB** multipart
  bound (`MAX_IMPORT_BYTES`, `MAX_IMPORT_BODY_BYTES`); path ≤1024 chars, no
  `\ :` or controls, no empty/./.. segments, last segment == filename.
- Response attributed strictly by requestIndex+path before any row applies;
  outcomes completed|failed|partial|aborted|busy; errors/notices render as
  stacked lines under chrome (`NotesImportErrors`/`NotesImportNotices`), never
  auto-dismissed by the control. Ambiguous/network failure never retries
  ("Check the graph before retrying."). Import POST awaits whole pipeline;
  UI nudges activity at click and +600ms. (Server pipeline: 04.)

### 2.6 Settings dialog — singleton modal, every tab and row

Shell (`components/settings/settings-dialog.tsx`, 587 lines): one instance app-wide; `920×620` max
(`w-[920px] max-w-[90vw] h-[620px] max-h-[85vh]`), `rounded-md`, pop animation
150ms scale .98→1 fade (reduced-motion: appears); backdrop `bg-background/80`
(no blur); header `h-15` CMU "Settings" `text-2xl` + close X (28px, hint
"Close (Esc)"); left nav `w-48` mono rows (active accent), sections in order:
**Providers, Agent, Appearance, Graph, Keyboard (hint "Stored on this device"),
General**, hairline, **Core plugins, Community plugins**, then one row per
enabled plugin. Content column scrolls `overflow-y-auto` and **locks entirely
while any MenuShell is open** (wheel/touchmove preventDefault via native
non-passive listeners; scrollbar and widths never move). Errors: single inline
alert box (`settings-error`) for section writes (not plugin sections).
Open(section?, row?): returning to the singleton first `popTo` through layers
top-down (stop on first non-closed; never force, never queue); deep-link row =
key id (env var) unfolded in Providers. Write discipline (must port):
one writer PUTs whole sections; only the **acknowledged canonical record**
(version 1 with the section present) is truth — request body never substituted;
missing/invalid ack → "Could not confirm saved settings. Your input has been
kept."; ticket ordering (late older responses cannot roll back newer acks,
incl. appearance); pending save finishing after close updates the reopened
instance; prompt-delete serializes against pending writes
(`settings-busy`/`delete-failed`/`deleted`). Loading states: "Loading
settings…" then "Settings could not be loaded — refresh to retry." on failure.
Esc in a focused settings text/number field **retains and commits** a valid
value (domain validation/clamp), never closes (§2.11).

**Providers (`keys-section.tsx` 1073 lines)** — groups in order:

1. *Model API keys*: table rows for stored provider keys (label left; docs
   "key ↗" 10px link + status right `…ab12 · 64 chars` / `· env` /
   "not set"). Catalog = 36 `AUTH_PROVIDER_KEYS` rows
   (`src/core/auth-keys.ts:108-145`, several sharing env vars; OpenCode Zen/Go
   share one credential, labeled "OpenCode (Zen / Go)"). Click writable row →
   inline editor in-row (paste field `h-7` mono "Paste key…", Save |
   Cancel | Delete-if-file-sourced; Enter saves; Esc folds **without saving**
   and without closing Settings; drafts survive folding/editor switches until
   Settings closes). Env-owned rows dimmed read-only (opacity-40, no editor).
   Unknown stored vars: muted mono id + masked, read-only, at table end.
   "+ Add a provider" last row (count badge) → MenuShell `w-72` fuzzy search
   ("Search providers…", clamped walk, Enter picks called-or-first) over
   keyless providers (env var right-aligned mono); pick opens inline paste
   editor beneath (multiple editors can stay mounted, inactive ones
   hidden+inert).
   Custom endpoint: row appears once configured ("Custom endpoint —
   {baseUrl} · {n} models · keyless|API key|API key missing", truncate 60%);
   editor = base URL input ("Base URL, e.g. http://localhost:11434/v1"),
   manual model IDs comma input, Auth select (Keyless|API key), env-owned
   note, reuse-key checkbox when target changed/keyReuseRequired, password
   field ("Leave blank to keep effective key" when present), Connect |
   Cancel | Disconnect (no confirm, only when previously configured);
   per-model pin rows (out of setup): model id + reported/fallback line
   ("Context: user pin|reported N|fallback 8192 · Output: …|fallback 4096"),
   context input `w-20`, max-output `w-20`, reasoning select
   (Use reported|Supported|Not supported), scroll `max-h-56`, "Save limits"
   (dirty-only; blank = unpin), help lines exactly as in code
   (`keys-section.tsx` custom-help). ETag `if-match` revision on PATCH/DELETE.
   Defaults: context fallback **8192**, output fallback **4096**, pin floor 1.
2. *Subscriptions*: ChatGPT + native (GitHub Copilot, Grok) connection rows
   (Connect/Manage, account select when >1, background-use toggle default on
   with hint "Background work counts toward your ChatGPT plan usage." /
   "Allow LearnHarness helper agents…", privacy notice text verbatim in
   `chatgpt-connection.tsx`/`subscription-connections.tsx`, disconnect confirm
   dialog, revocation warning "Account disconnected locally. Remote revocation
   could not be confirmed." + Dismiss). Dialogs are host modals (`max-w-lg`,
   `max-h-[85vh]`, `settings-dialog-pop`); busy guards block close per domain.
   In setup flow the same controls render without dialog chrome.
3. *External CLI*: Claude Code status row — label by state
   ("Not found" / "Version {v} · meets minimum" / "…update required" /
   "Version could not be checked"), enable toggle, "Check again" button.
4. *Dictation*: Deepgram key row (tool row) + **Dictation language** searchable
   menu (SettingsRow dimmed while dictation active; "Search languages…";
   catalog `src/core/dictation.ts`: Multilingual first + Nova-3 families with
   locale aliases, e.g. "English (en-US)"; factory default `en`; write is
   shared store with single-flight write, revision-guarded reads) + hint with
   Deepgram console link (Member role or higher).
5. *Search*: tool key rows for Tavily, Brave, Exa, Firecrawl, Ollama (the
   curated `AUTH_KEYS` tool catalog is exactly these five + Deepgram, with
   docs URLs in `auth-keys.ts:35-70`).
All key saves/deletes dispatch `lh:settings-saved "keys"` → catalogs/toggles
re-read live. Plaintext never returns; masked only.

**Agent (`agent-section.tsx` 1006 lines)** — groups Models / Tools / Context /
System prompts:

- *Models*: "Show/Hide advanced settings" toggle (reveals cache-retention
  triggers). Three slot rows **Strong** ("The main model for your sessions"),
  **Cheap** ("The assistants that research, build demos, and grade your
  work"), **Vision** ("The assistants that draw and read PDFs"). Each row:
  model menu trigger (`min-w-20`, "—" when unpicked, hint = `provider:id`)
  + thinking trigger (`w-20` fixed, shows resolved level for legacy unset) +
  (advanced) cache trigger (`w-40`, disabled without model). Menus:
  ModelMenuList `w-[22rem]` (fuzzy "Search models…", rows name + price
  "$in/$out" per 1M | "Unpriced" | "CLI billing" | "{label} (subscription)",
  second line provider · id + context tokens; vision filters to image-capable
  + all custom-endpoint models, image-capable first; footer "Runs every agent
  of this tier" or "No models — add a provider key in Providers");
  ThinkingMenuList `w-44` (levels off/minimal/low/medium/high/xhigh/max as
  supported, ✓ effective); CacheRetentionMenu `w-80` (Pi default unset |
  Don't request caching | Short | Long, with descriptions; trigger label
  "Cache: default|not requested|short|long"). Fresh model pick auto-populates
  thinking via default order (explicit stored level rides, server clamps).
  Non-Strong slots carry subscription background-use toggles inline.
  Catalog load failure: alert + Retry (`MODEL_CATALOG_LOAD_ERROR`).
- *Model catalog* row: hint cycles "Check Pi for new models" → "Refreshing…" /
  "Model catalog updated." / "No catalog changes found." / "No configured
  providers support catalog refresh." / "Could not refresh. Your current
  catalog is still available."; icon button spins while pending.
- *Concurrent worker requests*: number CommitInput (min 1 step 1, placeholder
  = resolved **8**); empty = unset (factory 8); invalid incl. `badInput`
  ("1e") → inline error "Enter a positive, safely representable whole number.",
  never clamped; fractional-exponent forms rejected exactly (8.0000000000000001
  invalid). No ceiling.
- *Tools*: Graph tools toggle (default on; whole row dimmed+disabled when
  `graph.enabled` off, hint switches to "Graph is disabled"); Quizzing
  segmented Multiple choice | Free recall (persisted as `tools.explain`,
  absent = choice); four toggles `Tool: research|demo|visual|pdf` (absent =
  on, writes explicit); File access block: "Restrict to listed folders"
  toggle (switch never discards folders; removing last folder never flips
  switch), hint states (broad / only-listed / restricted-no-folders),
  folder input ("Absolute path or ~/folder", Enter/Add button, error
  "Enter an absolute path or ~/folder."), folder rows with Remove; parse
  failure forces restricted display + config error line. Search engine row:
  menu Automatic | Tavily | Brave | Exa | Firecrawl | Ollama (keyed engines
  marked; unkeyed disabled), whole row dimmed when no engine key exists,
  hint = server reason line.
- *Context*: Compaction threshold number (placeholder/hint = resolved
  **150000**; empty unsets; floor **32000**, no ceiling; UI rounds via
  `Math.round` on commit at `agent-section.tsx:951`, server sanitizer floors via
  `Math.floor` on load at `src/core/settings.ts:919`);
  Include reasoning toggle (default off, OpenAI Responses only copy verbatim).
- *System prompts*: intro line "Use the switch to choose between the default
  and your saved override."; loading/failed+Retry states; sections Teacher,
  Prober, Practice, Shared (shared deduped last, usage hint "Used by X and Y").
  Row (`prompt-segment-row.tsx`): prose name (path de-dashed), usage hint,
  View default | Edit override/+ Add override (`w-[17ch]`), "In use: Your
  version|Default" (`w-[20ch]`) + toggle (disabled without override; dimmed).
  Dialog (`prompt-segment-dialog.tsx`): `max-w-4xl h-[720px] max-h-[90dvh]`,
  titles View default|Add override|Edit override, Markdown|Preview segmented,
  mono line-numbered editor (`prompt-text.tsx`, gutter mirrors scroll),
  Save/Cancel/Delete-override flows with discard-confirm state; outcomes
  saved|save-failed|activation-failed, deleted|delete-failed|settings-busy.

**Appearance (`appearance-section.tsx` 624 lines, `theme-cards.tsx`, `appearance.tsx`)**

- Theme grid (3 cols): header "Theme" + hint "{name} · {mode} · sets every
  color below" + Export JSON button (downloads active theme **with overrides
  applied**, tab-indented JSON + newline, filename `{id}.json`). Cards:
  literal-color preview (`h-11`: "Aa ai" sample in text/accent + 4 dots
  surface/accent/error/success), name + ✓ when selected, badge mode|custom;
  selected frame = 2px card gap + 1px accent ring
  (`0 0 0 2px var(--card), 0 0 0 3px var(--lh-accent)`). 11 presets in grid
  order: Default (dark), Catppuccin Latte (light), Frappé, Macchiato, Mocha,
  Rosé Pine, Rosé Pine Dawn (light), Gruvbox Dark, Ivory (light), Pastel
  (light), NvChad Onedark — exact hexes in `src/core/themes.ts:BUILTIN_THEMES`
  (Default: bg `#141414`, surface `#1c1c1c`, border `#434343`, text `#e6e6e6`,
  muted `#8d8d8d`, accent `#8d8d8d`, bold/italic/code `#e6e6e6`, error
  `#ef4444`, success `#22c55e`, warning `#f59e0b`). Custom cards get remove
  (trash, bottom-right); removing active → Default, overrides kept. Import
  JSON dashed card (min-h 108px): file `.json` parsed client-side
  ("{name} is not valid JSON"), POST `/api/themes`, server error verbatim in
  card; id = slug ≤64 chars, collisions `-2,-3…`, preset ids reserved;
  missing/invalid selected file falls back to Default and next appearance
  save repairs the selection.
- Colors block: heading "Colors · overrides on top of the theme, kept when
  you switch" + Reset all. 2-col grid, 12 rows in `THEME_COLOR_KEYS` order
  (background, accent, surface, bold, border, italic, text, code, textMuted,
  error, success, warning): swatch 16px + hex CommitInput (placeholder =
  theme value, hint "Empty = {theme}"), commit on blur/Enter. Override homes:
  background→`appearance.background`, bold→`mdRendering.boldColor`,
  italic→`mdRendering.italicColor`, other nine→`appearance.colors`.
  All 12 required `#rgb|#rrggbb` in theme files; first bad key named.
- Typography heading, rows:
  - Reading font: menu trigger (hint "Choose from your installed fonts",
    tooltip only while closed); menu `w-[18rem]`: DEFAULT row "Source Sans 3"
    + installed families (deduped, sorted, factory family excluded there) via
    `queryLocalFonts()` on first open (click-bound, cached for dialog life;
    bundled JetBrains Mono joins when OS list read) else curated fallback
    (Arial, CMU Serif, Courier New, Georgia, Helvetica, Helvetica Neue,
    JetBrains Mono, Menlo, Times New Roman, Trebuchet MS, Verdana) with
    footer "Common families — installed fonts could not be read" (empty enum)
    or "…your installed list needs the desktop app" (API absent/rejected);
    success footer "Your installed fonts". Search absorbs custom entry:
    typed query matching nothing → 'Use "{query}"' row. Empty/null = Source
    Sans 3. Installed copy wins by family name, bundled fills in.
  - Reading font size: number, placeholder 16, clamp **12–24** rounded;
    empty unsets (absence, never 0-clamped); non-finite rejects.
  - Code ligatures toggle (default off → `--lh-code-ligatures:none`; on =
    `normal`; code surfaces only).
  - Session names in serif toggle (default on; off → title font = prose font,
    weight 900).
  - Compact session list toggle (default off; §2.4).
  - Heading weight number placeholder 900, clamp **100–900** rounded; empty
    unsets.
  - Transcript width slider: min **46rem**, max position 122rem = Full,
    step **2rem**, track `w-40 h-1.5`, value label `{rem*16}px|Full`;
    commits once on release/step (native change), not per tick.
  - Adapt question layout toggle (default on; §2.10).
- Start expanded heading: three toggles (Your thinking / Why explanations /
  Agent thinking) writing `appearance.expandByDefault` through the queued
  disclosure-save chain (§2.3 semantics).
- Live application: vars set on `<html>` in insertion effect (before child
  layout effects); stale vars **removed** (reset actually reverts); mode class
  in layout effect; Electron chrome notified `{mode, background}` on change.
  Resolved factory appearance: theme default, bg null, colors {},
  fontFamily null, prose 16, ligatures false, serif true, compact false,
  transcript null, adaptive true, heading 900, bold/italic null.

**Graph (`GraphSection`, same file)**: Extraction toggle (default on;
hint "Off = the graph stops growing") | Graph rendering toggle (default on;
"Off = home shows the chains view"; data keeps working) | Extraction chunk
budget number (placeholder/hint = resolved **4096**; empty unsets; floor
**500**, no ceiling; UI rounds via `Math.round` at `appearance-section.tsx:617`,
server sanitizer floors via `Math.floor` at `src/core/settings.ts:902`). Writes
compose onto stored section, never drop siblings.

**Keyboard (`keyboard-section.tsx` 207 lines)**: scopes Global/Chat/Graph.
Row per registry action: label, binding kbd or "Unbound", Rebind |
Reset (per-action) controls; displayOnly rows show hint "Fixed — part of this
screen", never rebindable. Rebind capture: next non-modifier keydown wins
(`eventBinding` normalized), Esc cancels (claimed), repeat/composing ignored
for plugin rows; overrides saved to `localStorage lh:keymap` (overrides-only
JSON; empty map deletes key) + `lh:keymap-changed` event; dispatcher reads per
keydown (instant). Plugin rows appended per plugin with scope label +
"· Inactive: {reason}". Footer action: Reset all. No other Settings rows read
this store (device-local by design — GPUI must keep it out of the settings
record; see 01 for the file decision).

**General**: Version row ("Version {n|unknown}") + status line + Release
notes link (when homepage known) + Restart (only when downloaded) + Check
button (spinner while checking/downloading); Automatic updates toggle
(default on; hint "Check at startup and every 24 hours. Turning this off
does not stop updates already in progress or ready to install."; manual hint
"Checking downloads available updates. Downloaded updates install when you
quit the app."). Status texts: checking / downloading (versioned) /
up-to-date / downloaded-ready / "Couldn't check for updates. Try again later."

**Plugins sections**: Core plugins (list only) / Community plugins:
Restricted-mode card (shield when off; toggle button Turn on restricted mode|
Exit restricted mode, busy-guarded; off-state shows trust warning verbatim
`PLUGIN_TRUST_WARNING` + "Exiting restricted mode resumes any plugins you
previously enabled."), mode-error + Retry saving, catalog operation status.
"Build a plugin": Authoring skill download (`learnharness-plugins.zip`
version-suffixed), install-help details (allowed mode only). Installed list:
heading + Refresh (spins) + Open plugins folder (desktop only); per-plugin
row: name (+ repository external-link, catalog source), metadata line,
settings gear (enabled only), enable Toggle (disabled while busy/refreshing/
mode-changing, or restartRequired-not-enabled, or manifest-less-not-enabled),
Uninstall (catalog-installed, disabled+explained title while enabled).
Per-plugin settings page: title = manifest name, error alert, loading
"Loading plugin settings…", function settings → mount point, schema →
generated rows (plugin-settings-rows: text/number/toggle/select/slider rows
over the same controls), else "No settings available."
Community catalog browser (`community-plugin-browser.tsx`): dialog
`1280×768` max (`95vw/85vh`), list+detail split (stacked narrow): search
("Search plugins…"), listing cards (name, credit footer link), detail header
(serif title), README via sanitized `CatalogReadmeMarkdown` (image budget
`COMMUNITY_README_IMAGE_COUNT = 12` distinct approved URLs,
`src/core/community-catalog.ts`, width cap 4096), Install/Update/Uninstall + enable controls, operation
status lines. Scrollbar-compensated right padding (classic bars consume the
inset; overlay bars don't) — same law as §2.11 scroll geometry.

### 2.7 Setup dialog and CTAs (`setup-dialog.tsx` 614 lines, `setup-cta.tsx`)

- Dialog `640px` max (`max-w-[90vw] max-h-[85vh]`), settings-pop, CMU title
  "Set up your models" (aria), close X. Closable bias: Esc/backdrop/X always
  close without configuring — **the gate is send interception, not the dialog**.
- Stage derivation: catalog unknown → loading "Loading models…" or error +
  Retry; no keyed provider and no saved selection → **Stage 1 first-key**:
  provider menu trigger (`w-96` max, menu `w-[22rem]`), key input + Save
  (`PUT /api/keys/:id`), error alert; save dispatches keys signal, dialog
  stays mounted and flips itself. Subscription connect controls also render
  here (ChatGPT/catalog-unavailable → Retry reloads once, per
  `docs/getting-started.md`).
- **Stage 2 pickers**: Strong → Cheap → Vision in that order; each row:
  "Needed" badge when slot missing, model trigger (min-w-40) + thinking
  trigger (`w-24`, disabled without model), menus as §2.6 (`w-[22rem]` /
  `w-44`); vision filtered image-capable. Missing slots may be reduced:
  with some saved, only missing required (saved disconnected selections and
  edits retained internally); connecting a provider with all slots already
  saved closes setup. Save button (disabled until all required picked)
  PUTs models section, `onDone(models)` closes; **never sends the draft**.
- CTAs: zero-keys pill "Add a provider key" takes precedence over
  "Set up your models" pill (both `px-3 py-1.5 text-xs rounded-sm border
  bg-card`, hover accent/border). Truth = `GET /api/keys` provider-key
  presence (tool keys don't count; custom-endpoint key counts) + catalog
  slots; live via settings-saved signal. `selectedModelUnavailable` (known
  route missing from catalog) opens the model picker explicitly — never an
  automatic substitution; unknown metadata defers to server admission.

### 2.8 Side-thread companion (`side-thread.tsx`, `use-side-thread.ts`, `side-thread-float.ts`)

- One durable side conversation per explanation+question segment (teaching and
  practice). Entries: quiet speech-bubble button at segment boundaries
  (`data-side-segment-id`, `data-has-history`; aria "Ask a side question" /
  "Open side conversation"), selection-toolbar Ask, Mod+J
  (`toggle-question-thread`: only while a question waits), "Go to current
  step →" when the open thread is an older segment (preserves docking +
  per-thread drafts; older threads stay usable, receive latest visible lesson
  per request). Never silently switches conversations as the session advances.
- Modes: **panel** (docked `aside w-[22rem]` (352px) border-l, opaque
  `bg-background`) and **popover** (floating `fixed z-60`, `bg-background/50`
  = **50% opacity + `backdrop-blur-[18px]`**, `rounded-xl border shadow-xl`,
  `p-3`). Pin/Unpin button swaps (aria "Dock side conversation"/"Float…").
  Close = hide only (view detaches; thread attach resumes a still-running
  answer). Enter inside stays inside (incl. docked); main dictation keeps its
  own claim (side recording never blocks main submit).
- Floating geometry: preferred width **416px**, edge inset 8, gap 8;
  composer-anchored placement = composer width above composer, max-height
  `min(60vh, space above)`; passage-anchored = menu placement beside rect.
  All 4 edges + 4 corners resize (opposite edge anchored, min width 416
  preferred / viewport wins, min height **160px**); chosen size survives
  conversation switches while floating; dock keeps 352px. Drag by header
  (`cursor-grab`, clamped viewport−8), clears only the macOS traffic-light
  corner (92×60 physical, closest-edge resolution). Panel/popover both mount
  in-flow in chat layout (panel is a flex sibling, not an overlay).
- Body: passage quote card at top when opened from selection ("Show in the
  lesson" → reveals source §2.3 arrival). Messages: learner right-aligned
  bubbles `max-w-[70%] rounded-xl bg-muted px-3 py-2 text-sm`; helper replies
  unboxed prose. Streaming answer region; failed question retained with
  Retry; error line. Footer: "Go to current step →" (when stale segment) +
  composer surface (opaque card `rounded-[10px]`, textarea `min-h-9 pr-14`
  `maxLength 8000` (`SIDE_QUESTION_MAX_CHARS`), placeholder by state) +
  inline mic toggle (28px) + send/stop 36px button; side mic meter = 3 bars
  (heights `2+12·scale·level`, scales .6/1/.6, 75ms transition, silent = flat).
  Dictation destination is explicit per thread (`side:<id>`): shortcut follows
  side-composer focus, a run keeps its starting destination, closing finishes
  it into that draft.
- Drafts: per-thread in-memory map (`draftFor`/`saveDraft`), survive switches
  and close; main-composer working text (`workingRef`) rides only when the
  open segment is current. Side answers are **not app turns** (server contract
  in 03): UI consumes fetch + NDJSON stream (`text` replaces streamText,
  `thread` adopts snapshot, `done`/`error` terminal), uncertain-request
  de-duplication by segment+text+quote, resync via `side-chats-changed` +
  `record-changed` + channel resync. Stop keeps partial reply.
- Cite vs Ask are separate: Cite inserts atomic quotation chip into
  last-focused main composer/thinking field (§2.10); Ask opens companion.

### 2.9 Dialogs, menus, popups — complete inventory

All host dialogs share `HostDialog` (§2.11): portal to body, z-rank
`100 + layer.order`, backdrop-dismiss requires both gesture endpoints on the
backdrop itself (primary button 0), `RemoveScroll` + non-looping focus trap +
`aria-hidden`/`inert` on covered layers.

| Surface | Size / look | Close guards & notes |
|---|---|---|
| Settings | 920×620 max, `bg-background/80` backdrop | singleton, `popTo` return; field Esc commits (§2.6) |
| Setup models | 640px max, same backdrop | always closable; draft preserved by caller |
| Abort confirm (turn/question/problem) | `max-w-sm` card, `bg-background/80 backdrop-blur-sm`; copy: Abort this turn?/Dismiss this question?/Discard this problem? + busy suffix "The working turn stops too." | Esc on popup cancels (its own layer) — never chains; no busy lock |
| Delete session/folder | session name mono-sm, red title; traces checkbox **unchecked by default** ("Also remove its graph traces" body verbatim in `delete-session-dialog.tsx`); folder copy pluralizes + notes-move sentence | busy blocks Esc/backdrop/Cancel (returns `blocked`); 409/503 retryable verbatim server line, Try again = Delete again |
| Delete node(s)/folders | names mono-sm capped 8 + "and K more"; permanence line; 409 `extraction_running` → "An extraction is running — try again when the activity dock drains." + Try again | busy consumes Esc without closing |
| Delete sources/folders | names capped 8; contributions paragraph; sessions checkbox (unchecked default) with both-ways copy; originals-never-changed line | busy blocks close |
| Prompt segment | §2.6 | discard-confirm inside; focus returns to row |
| Connection (ChatGPT/subscriptions) | `max-w-lg`, backdrop z-60 `bg-background/80`, pop | domain busy (login/control) guards; Esc folds editor variant in Settings reuse |
| Community catalog | 1280×768 | list/detail; Esc closes (host dialog) |
| Cheat sheet (`?`) | `max-w-[36rem] max-h-[80vh]`, backdrop `bg-black/50`, pop | grouped Global/Chat/Graph + per-plugin sections, live bindings, "Unbound" |
| Startup message | `max-w-xl max-h-[85vh]` | opening-lease: only when no modal/popup foreground, window focused, before deadline; any key/pointer/wheel/drag/blur interrupts permanently; dismiss persists (Electron store) |
| Update banner | fixed bottom-right card (not a layer) | dismiss hides version for this window only; Restart + X |
| Session context menu | `w-52` | Rename/Export/Delete + coverage (§2.4) |
| Folder context menu | `w-52` | Rename/New subfolder/Delete |
| Node context menu | fit-content | Delete only |
| Model/thinking/cache/provider/font/language/search menus | `w-[22rem]`/`w-44`/`w-80`/`w-72`/`w-[18rem]`/`w-44`; `rounded-xl border bg-card p-2 shadow-xl` | MenuShell §2.11; search menus clamp-walk, others wrap-arrow |
| Stats detail popover | width fit, list `max-h-56` | outside/Esc close, focus return |
| Graph cost panel | `w-80 max-h-[60vh]` | same |
| Graph settings panel | `w-72 max-h-[60vh]` | same |
| Coverage detail | ring popover | same; refresh coalesced trailing |
| Folder filter popover | panel (tree checkboxes) | Esc→trigger focus |
| Citation quote card | quote block `max-h-64` scroll + optional comment + "Go to source" | fragment-local state |
| Citation comment popover | anchored to cited text (highlighted range) else chip; editor §2.10 | dismissal commit rules §2.10 |
| Metadata popover (practice) | `w-80`, below trigger always, clamped `left ∈ [8, vw−328]`, **any scroll closes** | portal to interaction owner |
| Selection toolbar | fixed, `z-50`, max-width `100vw−1rem` | actions §2.10; pointerdown prevented (selection survives) |
| Attachment popup | centered over paperclip, clear of composer, `max-h min(60vh, …)` | Files… / Folder… (desktop) or explanation notice |
| Plugin menu | `w-56` | repeated same-anchor `openMenu` toggles closed sync (§2.11) |
| Plugin dialog | `max-w-lg max-h-[85vh] rounded-xl shadow-lg`, backdrop blur-sm | no host title row; corner X; title = a11y name |
| Plugin surface (view) | fills page-body bounds; dimmed default `bg-background/80 backdrop-blur-sm` (Chains-like) or opaque | view layer, not modal; covered bodies inert+aria-hidden, stay mounted |
| Plan popup / Mermaid+figure+image focus | session-area absolute inset-0, `bg-background/80 backdrop-blur-sm p-4`, rank `100+order` | view layers; Esc/X close; pan/zoom §2.10 |
| Chains overlay | absolute inset-0 `bg-background/80 backdrop-blur-sm` | view layer (§2.5) |
| Knowledge picker (plugin) | pane-view (sidebar excluded+interactive) from page owners; full-window modal from dialog/Settings owners | "Done" action; native clearance; owner-expiry closes |
| Dictation language menu | MenuShell `w-…` searchable | §2.6 |
| Passive tooltips | `z-50`, delay 500ms (§2.11) | never own layers/Esc |

Delete dialogs' destructive pair everywhere: `border-destructive/50
bg-destructive/10 text-destructive hover:bg-destructive/20` 12px buttons —
GPUI must reproduce as tokens, not hard-coded red (themes carry `error`).

### 2.10 Component inventory grouped by function

**Shell / navigation**

| Component | Contract (numbers) |
|---|---|
| `sidebar.tsx` AppShell/SessionsSidebar (1217L) | §2.4 whole; shell = sidebar + `FilePathDropZone` content + keyboard + plugin widgets + startup message |
| `top-bar.tsx` (92L) | `h-15` (60px) always; drag band with auto no-drag for native interactives; `select-none`; sidebar toggle first; consumer brings title `font-title text-3xl` (session/plugin view names only — home/drafts/chains render **no title**); `drag={false}` only for rename mode. Overlay twin: a covering surface's TopBar must be last child (mask order) |
| `sidebar-folders.tsx` (151L) | indent 18px/depth, compact row `h-8`, open-folders key above |
| `lh-mark.tsx`, `ui/glyph-mark.tsx` | LH wordmark `size-6` home link; ✓/✗ baked outline glyphs (no font dependence) |
| `session-navigation.tsx` | hash arrival, 16px top offset, flash 2000ms (§2.3) |
| `session-find.tsx` + `session-find-dom.ts` | Mod+F bar (input + count `aria-live` + prev/next/close 28px buttons), literal case-insensitive over displayed text incl. offscreen scroll, excl. hidden/collapsed, drafts, embedded docs; Enter/Shift+Enter step wrap; Esc closes+clears+restores focus; query+position retained per session, reset on switch; highlights via CSS `::highlight` (primary 25% mix / active solid primary) — maps to `gpui-component::text::RangeHighlight` + `TextViewState::set_range_highlights` / `reveal_range` (§3.3); foreground menu/dialog outranks |
| `update-banner.tsx`, `settings/update-settings.tsx` | §2.6/2.9; revision-guarded snapshot (late subscriber safe) |
| `startup-message.tsx` | §2.9 lease rules; body = `PassiveMarkdown` |

**Composer family**

| Component | Contract |
|---|---|
| `composer.tsx` (243L) `Composer`/`ChatSessionComposer` | Row only; shell p-1.5 (6px) → buttons `rounded-[10px]` (16−6), 40px. Placeholder default "Ask, answer, or steer the lesson…". `enterAction`: busy+canSend→send(steer), busy+empty→stop, else canSend→send, else nextProblem→next, else none. Button morphs: send `CornerDownLeft size-5` primary (disabled opacity-40 when idle-empty) / Stop `Square size-4` secondary when busy-empty / **Next problem** wide green (`bg-success`, px-4, uppercase 12px + ArrowRight) only empty+pause+not busy. Enter/Mod+Enter send, Shift+Enter newline. Local keystroke state synced by revision; parent draft in ref |
| `path-input.tsx` (385L) + `path-input-dom.ts` (308L) | Controlled plaintext `contentEditable` editor; **string is the only state**, chips (file paths, citations) are atomic views; React never reconciles editor DOM. Features: caret/selection save-restore across blur, undo history (`PathInputHistory`: Mod+Shift+Z redo when Mod+Y rebound away), paste/drop insertion at caret (`lh:insert-file-paths`), citation insert/update/remove events (`lh:insert-citation`, `lh:update-citation` with spaceBefore/After ownership), single-line mode (strip CR/LF, Enter to caller), `data-[empty]` placeholder via attr. GPUI: build on `gpui-component::input::Input`/`Textarea` + verified `InlineToken` / `InlineTokenSpan` / `InputContent` / `InputToken` atomic byte-range token API (§3.8) |
| `file-path-chip.tsx` | Chip render + `PathText` (plain-text path recognition in transcripts); directory refs carry trailing separator (`directoryReferencePath`) so folder icon survives reload; older unmarked paths stay unmarked |
| `attach-files-button.tsx` (195L) | Paperclip 40px; popup placement centered on button, clears whole composer (`maxHeight min(60vh, composerTop−gap−8)`); desktop: Files (multi, any type, `getPathForFile` via `webUtils`, unusable paths skipped+counted) via native open dialog path-picker seam + Folder (single directory, empty ok) via `lh:attachment:pick`; browser: button shows explanation notice (aria-disabled, tooltip intact). Placement constants edge 8 gap 4 |
| `file-path-drop-zone.tsx` (118L) | Content area only (sidebar excluded, but drops on sidebar preventDefault nav); drag counter depth; directory detection via `webkitGetAsEntry().isDirectory` only (never traverse); skipped count notice ("No local file paths were available…"); browser notice verbatim `BROWSER_NOTICE`; success notice dismissible. Path validity = rooted-path rule (`quoteFilePath`) |
| `composer-actions.tsx` | §2.1/2.2 pick bar; NodePickerControl chip geometry (`rounded-full px-3 py-1.5`, dashed when 0) |
| `model-picker.tsx` (350L) + `model-catalog.ts` | §2.3 StatsBar binding; catalog fetch shared, `MODEL_CATALOG_LOAD_ERROR` + retry; `catalogLimits` map provider:id→context (null omitted; CLI uses session report) |
| `model-picker-pill.tsx` | 13L pill trigger shared by surfaces |
| `queued-steers.tsx` | Right-aligned lines above shell, `max-w-[240px]` truncate, 11px muted/60, no container; line dies when its steer id lands in messages; parked steers keep line |
| `submitted-images.tsx` | Native bytes only (`data:mime;base64`); preview box = prose-size × leading × 5, `max-w min(100%,box)`, click → fullscreen overlay with natural size |

**Thinking fields & disclosures**

| Component | Contract |
|---|---|
| `thinking-block.tsx` (100L) | §2.3 geometry verbatim (rail `calc(3ch-14px)`, gap 14px, py-1, pr-4, in-card = no band) |
| `reading-thinking.tsx` (121L) | Card `bg-card/60 rounded-2xl px-3 py-2`, label "Thinking while reading", field `max-h-40 py-0.5` (2px absorbs 22px font box vs 20px lh-input line), placeholder "Whatever comes to mind as you read."; mounts only teach-check-unrevealed; dictation claim only while unrevealed; Enter/Mod+Enter opens check (finish dictation first), else newline / Mod+Enter blurs; Esc stops dictation (claimed); rides answer as separate `readingThinking` channel |
| `question-dock.tsx` thinking/answer fields | §2.3 dock: select modes "YOUR THINKING" placeholder "Why this answer? Whatever comes to mind." min-h teach 72px / probe 40px, max-h-48; text mode "Your answer" placeholder "Type your answer…"; hint row "↵ submits · ⇧↵ newline" or "compacting session…"; Submit button h-9 px-3.5 rounded-[6px]; fields `bg-background/60 rounded-[10px] border/70 focus-within:border-primary/50` |
| `disclosure-store.ts` | §2.3 store semantics |
| `ai-elements/reasoning.tsx` | §2.3; auto-close delay **1000ms** |

**Dictation** (`dictation.tsx` 866L, `dictation-state.ts`, `dictation-preference.ts`, `dictation-language.tsx`, `plugin-dictation.tsx`)

- Engine: mic → AudioWorklet PCM linear16 16kHz mono (`/worklets/pcm-capture.js`) → Deepgram streaming WS directly from renderer with short-lived token (`GET /api/stt/token`; real key server-side; `["bearer", token]` subprotocol). Params (owner-tuned, in `src/core/dictation.ts` `deepgramListenUrl`): model nova-3, `interim_results=false`, `endpointing=300`. Audio never loops through server. **RS correction (STT3a, assessment §6.3):** five engines — Deepgram streams via the server-hosted driver in `lh-server` (GPUI feeds PCM frames only, never a renderer-side socket); `openai`/`groq`/`custom`/`parakeet` go through batch `App::transcribe_batch` with a recording-time config snapshot (stale snapshot ⇒ 409) and pre-mic setup refusals (no engine / keyless / unconfigured ⇒ never opens the mic). STT3a GPUI ships batch-first: Deepgram-configured recording is refused pre-mic until the streaming wiring (STT3b).
- Deferred transcript: finals buffer during run, flush **once at teardown** into the fixed destination (nothing textual renders during recording). `joinDictation` = trim-end + single space. Finish-then-continue: submits `await finishDictation()` first (mic dies, CloseStream, finals land, then payload built from ref mirrors). Esc = cancel+discard (buffer cleared before teardown); stop (button/Mod+D) keeps. Navigation cancels without appending elsewhere.
- Startup: optimistic meter from click; token ∥ mic concurrent; persistent app-lifetime AudioContext + memoized worklet; frames before OPEN queue capped **256 frames (~32s)** oldest-dropped, flush in order; warm token TTL **3min** (pre-mint at mount + after each run, fresh mint on reconnect-once; stale-token handshake self-heals); mic cannot pre-warm (getUserMedia). One window-wide recording owner acquired synchronously at start (`DICTATION_ACTIVE_ELSEWHERE` otherwise); generation counter invalidates stale async handlers; abnormal close → exactly **1** reconnect with fresh token; stop safety net **3000ms** if Deepgram never closes.
- Meter: own 60ms tick (`METER_TICK_MS=60`), **never resets** (latest RMS held); RMS→level: dB floor −50 / ceiling −10 clamp 0..1; ring **48 cells** (~2.9s), adaptive count `clamp(8..48, floor(width/4))` (4px pitch = 2px bar+2px gap), bar height `2+round(v·14)px` in 16px row. Only the strip re-renders (16/s), never the page.
- Targets (exactly one claim): pending question answer/thinking field (text mode→answer, select→thinking) > reading-thinking (while teach check unrevealed) > practice thinking > composer/topic. Explicit destinations (side thread, plugin) never claim/fallback. A run keeps its starting destination even if focus moves. Submit paths await their own destination's finish (main submit never waits for side recording).
- Bar (`DictationBar`, stats-bar middle slot): idle = full-width `h-7` quiet button (mic 14px + "Dictate", `bg-card/50 backdrop-blur border/50 shadow-lg`); error swaps label (full text in tooltip), keyless error click → Settings Providers→Deepgram row + clear; active = destructive-tinted Stop pill (`h-7 px-2`) + pulsing dot + meter; stopping = spinner, button disabled. Mic constraints: `{channelCount:1, echoCancellation, noiseSuppression, autoGainControl}`. Errors: permission denied → "Microphone permission denied"; keyless 503 → client line "Dictation needs a Deepgram key" (click deep-links).
- Phases: idle|connecting|recording|stopping. `isDictationActive()` module flag feeds the Esc fallback (§2.11).

**Question dock & cards** (`question-dock.tsx` 1213L, `question-layout.ts` 667L, `use-question-layout.ts`, `question-core.ts` in core, `confidence-rail.tsx`, `answered-card.tsx`, `question-preview.tsx`, `malformed-question.tsx`)

- Modes: quiz (single/multi-select + confidence + "I don't know"), ask (options→select machine, no options→text), explain (free-recall text; commitment hidden until reveal). Canonicalization: probe→quiz, recall→explain for dock logic; chip labels carry tool's own name (Probe/Recall/Prediction/Check/Explain/Question; multi adds "· select all that apply").
- Collapsed bars: scroll-collapse = kind chip + one-line `QuestionPreview` (parser-prefix: whitespace-collapsed text, emphasis/strong/delete kept, links keep label styling only, stops before code/math blocks or after N inline maths) + "Answer ↓"; reveal variant = play disc + "Check your understanding" + preview + "Open ›". Expanded form stays **mounted hidden** while collapsed (selection survives).
- Options: deterministic shuffle seeded by toolCallId (client+server same order, hydration-safe); rows `rounded-lg border px-3 py-2 gap-3 text-sm`, mark 16px (square multi / round single, letter 10px inside when lettered — `displayedOptionLetter` by display order), selected = `border-primary bg-accent`; "I don't know" dashed row (quiz) clears selection; "Other…" dashed row (ask) with single-line PathInput (placeholder "Type your own answer…", typing selects row, Esc leaves input keeping selection, Enter submits incl. Shift+Enter). Option labels/descriptions = full Markdown via `ToolContentResponse` (ask descriptions; quiz descriptions never render); question/context same. Picking Other never clears thinking.
- Confidence (quiz only): stops **[0,30,50,70,90,100]**, default index 2 (**50**); rail colors `#ef4444,#f97316,#eab308,#84cc16,#22c55e,#10b981`; rail height 6px (h-1.5) inset 8px each side of 16px track (wrapper h-4); ticks at 30/50/70/90 at foreground 35% under fill, fill transparent past value; thumb 16px stop-colored; value slot `w-[4ch]` centered ("—" when IDK, row opacity-40, no value sent on IDK). ALWAYS sent on quiz answers (buildAnswer drops on IDK) — untouched 50 ≡ deliberate 50.
- Keyboard machine (expanded select only; §2.11 full law): ↑/↓ clamped walk options→trailing row, focus follows while in rows; Space = click walked row (no walk → page scroll); ←/→ confidence stops (dead on IDK, never in typing fields, slider excluded from Tab cycle); Tab toggles rows↔thinking; typing surfaces/modded keys excluded. Text mode: Enter submits.
- Submit: `canSubmit` = text non-empty | IDK | Other non-empty | any selected | plugin pending input. Finish-dictation-first; snapshot draft (selection/thinking/other/text/confidenceIndex) before optimistic unmount; answer = tool result of the question call via one input event (§2.3). Compaction/preparing disables.
- Adaptive layout (`appearance.adaptiveQuestions`, default on; native questions only, expanded only): stacked = max(default, unbreakable need) capped at transcript width; columns = question left / options+confidence right / thinking full-width below. Column floors: hard min = max(**23rem**, unbreakable), useful max = max(**70ch**, unbreakable, media natural); diagrams/images shrinkable preferred-min. Trigger: question height ≥ answer height at default width (tolerance 1px). Solver: 16px width grid, binary crossing search for lowest height then narrow each column; identity preserved across switch (same subtree, classes only; reading anchor + focus restored). Default geometry: container 46rem, chrome 2rem+2px, base = container−chrome, floor 23rem; dock cap = min(transcriptMax, blockW−rem). Pads: stacked `px-4 pt-3`; columns question `pl-4 pr-3 pt-3 pb-2`, options `pl-3 pr-4 pt-3`, confidence `pt-1.5 pb-3.5`; gaps: column gap 1.5rem, answer inset 1.75rem. Recompute only on question/content/width/font change — never typing. AnsweredCard reuses solver via stand-in.
- `QuestionPreview`: single-line ellipsis preview (parser-cut, §above); used in bars + side entries.

**Practice dock & cards** (`practice-dock.tsx` 219L, `practice-cards.tsx` 301L)

- Active problem replaces composer. Dock: statement area (eyebrow "Problem", prose 15px, capped `--dock-max-h` fallback 40vh, internal scroll) + "YOUR THINKING" field (placeholder "Work here, think out loud.", min-h-16 max-h-64) + hint/Send row identical to question dock ("Submit thinking" or plugin "Submit"). One lane: Enter/Mod+Enter sends (non-empty after finish-dictation), Shift+Enter newline; window Enter submits even unfocused. Many submissions per problem, each a turn. Commitment (`modelSolution`, decision points) **never renders** in dock.
- Collapsed bar: chevron-down-rotated + "Problem" + truncated statement; expanded form stays mounted hidden (trace survives fold).
- Cards: `ProblemCard` always-open record (statement only, `lh-card-enter`); `ConcludeCard`: "Concluded" eyebrow + outcome badge (Solved=success / Solved with hints=warning / Surrendered=error / Moved on=muted; Dismissed = one muted line "Problem dismissed."), verdict 50% prose, divider, "Model solution" hero verbatim; `ThinkingCard` = unified `ThinkingBlock` (legacy commit flag ignored). Metadata popover (§2.9): mode/targets (names lazily resolved from `/api/graph` id→name map, failures degrade to raw ids)/outcome/hint rung/miss class/retest yes-no.
- Pause (post-conclude): composer placeholder becomes "Ask anything, or press Enter for the next one."; empty Enter / green Next button sends `{type:"next"}`; any typing turns Enter back into send.

**Citations & selection** (`citation-chip.tsx`, `citation-actions.ts`, `citation-source.ts`, `citation-comment-editor/popover.tsx`, `selection-text.ts`, `selection-actions.ts`, `selection-toolbar.tsx`, core `citations.ts`)

- Selection capture: native Range → exact-text selector (source message id + start/end + prefix/suffix context) independent of side-thread segment. Toolbar (fixed, §2.9): Cite first; plugin actions may append. Buttons `size-xs` outline popover-styled; `onPointerDown preventDefault` keeps selection alive; disabled actions show reason as aria-label (label swapped, button disabled). Position: clamped to viewport both axes (`resolveSelectionActionPosition`), hidden when selection rect not visible (scroll/resize re-evaluated via observer).
- Cite: inserts atomic chip `[text][citation link]` into **last-focused eligible** main field (composer or thinking; side composer is not a cite target), saved caret restored; link encodes version/chat/message/text/selector + optional comment; on send, expansion to quoted form for the model (core). Chip (`max-w-[16em]`, `rounded border bg-muted/50 px-1.5 py-0.5`): click opens quote card (blockquote `max-h-64` scroll, comment, "Go to source" → reveal: scroll passage to 16px top + pulse highlight 2000ms shared with hash arrival); composer chip pencil → comment popover.
- Comment editor: textarea rows 2 (`min-h-16 max-h-40`), max **8000** chars (`CITATION_MAX_COMMENT_LENGTH`); Enter saves, Mod+Enter saves-and-sends, Shift+Enter newline, Esc cancels; click-away/focus-out commits a valid draft, over-long draft keeps popover open (never dropped); unchanged/empty-extra dismisses without write. Anchored to highlighted source range when resolvable else chip; while open the source range stays highlighted.
- Transcript chips are buttons (link is the atom); comment only editable in composer variants.

**Plan** (`plan-block.tsx` 831L, `plan-layout.ts` 410L, `plan-window.tsx`)

- In-chat block: frozen snapshot exactly as carried (never re-derived), borderless, full column width, monochrome (card fill, strong-line stroke, foreground text), labels capped at prose size (`textCap`), click (`aria-label="Open the full plan"`) → popup. ViewBox padded `GRAPH_PAD=8`.
- Popup: live tree (latest from transcript) with statuses derived at click/render from tagged calls (visited/current/upcoming), glow on current (yellow fill `/25` under blurred halo: margin 8, blur σ5, reach 8+3·5=23 = `POPUP_PAD`; in-chat block has no glow and pads only 8). Session-scoped absolute overlay §2.9; header "The plan / live — statuses derive from your check outcomes"; viewport pan/zoom = shared fit-floor machine (§2.10 overlays): fit zoom `clamp(min((vw−16)/bw,(vh−16)/bh), floor .02, max 1.5)`, zoom ceiling **4×**, wheel factor `exp(−dy·0.0015)` (line mode ×16), step buttons ×/÷1.25, pan locked at floor (re-fit+recenter), transform transition 180ms ease-out / opacity 160ms (off while panning or pre-settle; content hidden until first fit applied).
- Layout engine: dagre (`dagre-d3-es`, mermaid's fork) placement + d3 `curveBasis` edges; box geometry: PAD_X 16, PAD_Y 9, line-height 13/11×font, min height 2 lines+padding (=44px at 11px), NODE_W_MIN 96, MAX_LINE 12.75em, gaps X24/Y48, stroke 1, arrowhead path baked (104-unit glyph scaled: H=16·(1/1.5), W=50.2·H/104). Labels measured in **real font** (hidden SVG `<text>` measurer + HTML breaker div; grapheme-exact line breaks, Hangul keep-all, words never split — over-wide word widens box); SSR stand-in = per-class char widths fitted to Source Sans 3 11px (narrow 3.1 / wide 9.2 / cap-digit 6.0 / else 5.4, ±4px/line, space-wrap only). Sentinel "Hamburgefonstiv 0123 漢字" ResizeObserver invalidates on font load/size change; every status draws at heaviest weight (current=medium) so boxes never shift.
- Marginalia: §2.3 flank rules; `MARGIN_PAD = GRAPH_PAD+16`; live statuses on every render (glow moves when a tagged check streams in); phantom-target law: wrapper unmounts when no tree.

**Artifacts** (`components/artifacts/**`, registry `index.ts`)

Registry (tool → renderer): research→JobCard(dispatch), pdf→PdfJobCard(dispatch), demo→DemoCard/dispatch, visual→VisualCard(dispatch), show_image→ImageCard, probe_done→ProbeDoneCard, read/ls/find/grep/list_sessions/list_propositions→ToolCallCard, problem→ProblemCard, conclude→ConcludeCard. Unregistered tools render nothing inline (except live/error lines in chat). While `input-streaming`: `LiveToolCard` (braille+shimmer activity label + headline arg + expandable streaming input JSON `max-h-32`).

| Card | Contract |
|---|---|
| `DispatchCard` | Ack box for background tools. Unknown/running → live card (spinner+activity+elapsed); models-refusal → quiet "needs model setup" + Set up models; key-refusal → "needs a provider key" + Add a key; settled → one-liner check/X + kind label ("Research agent","Demo agent","Figure agent","PDF reader","Plugin worker") + finished/failed. Result itself arrives as steer card below — never duplicated |
| `JobCard`/`PdfJobCard` | Dispatch-only wrappers; briefs render from steer (`ResearchBriefCard`/`PdfBriefCard`: markdown + "Pages read: …" / "Pages consulted: …" lines when longer; failure card when brief missing/starts "PDF failed") |
| `SubagentSteerCard` | research/pdf success → quiet complete badge (`WorkerResultDetails`: check + "Research complete · N sources" / "PDF reading complete · read N pages", "view brief/hide brief" toggle, body collapsed); failure → full brief card. Aborted → chip (X icon + kind + "aborted by the learner"). Delivery failure → alert card verbatim failure text. Undisplayable → muted fallback line |
| `DemoCard`/`DemoOutputCard` | Dispatch while ack; output = **sandboxed iframe** `sandbox="allow-scripts"` (no same-origin), `srcDoc` = HTML + injected bridge (ResizeObserver+resize+load+50/400ms posts → parent heights clamped **80..2400**, default 360; `window.onerror` → error chip). Inverted persisted (`details.ui.inverted` via artifact-ui POST) with filter `invert(1) hue-rotate(180deg)` incl. page+content. Error chip button feeds error back as teacher message (fix loop via `ChatActionsContext.sendText`). Download `{slug}.html` (slug: NFKD-fold, non-alnum→`-`, cap 64, fallback "demo"). Iframe scrolls disabled after first resize (bridge height is content-box; internal scrollbar would trap wheel) |
| `VisualCard`/`VisualOutputCard` | Dispatch while ack; figure from steer. Displayed as SVG **image document** (`data:image/svg+xml` via `svgImageSource` repairs: add missing root xmlns, `&nbsp;`→`&#160;` outside comments/CDATA/PI; downloads keep original SVG). Sizing: declared px width → natural `w-fit` else full-width; annotated learner images `max-h-[60vh]` never enlarged, no invert switch (photo); ordinary figures invert persisted same filter on white holder. Download `figure.svg` (learner image embedded for annotated). Expand → session overlay white stage |
| `ImageCard` (show_image) | Validated snapshot details (64-hex id, png/jpeg): picture (`max-h-[60vh]`, w-fit wrapper) + caption row ("Image" + caption left, expand/download right); loading/failure status lines; invalid details → muted card; non-output → ToolCallCard. Download name = stem + stored extension |
| `ToolCallCard` | Collapsed one-liner (tool + headline arg: path for read/ls, pattern find/grep, session id list_propositions; `max-w-2xl`), expand = full input/output verbatim (strings as-is; image-bearing read → text + "[N image(s) attached to the model]"; else JSON pretty 2-space). Session slug never resolved |
| `LiveToolCard` | §above; settles into registry card |
| `ProbeDoneCard` | Collapsed `details` "Probe assessment · N strands"; expand = per-strand name (medium) + assessment (muted) + summary; refusal/malformed/writing notes small; unparseable input NEVER renders (schema parse gate); transcript-honesty only |
| `PluginWorkerCard` | Persisted fallback always readable without plugin: label/status header owned by host, body = plugin renderer if registered else markdown text + collapsed "Task details" JSON (`max-h-64`); `formatError` alert line; presentation collapsed|expanded from registration |
| `SteerCard` dispatch activity | live elapsed ticking (`dispatch-card-elapsed` tests pin format) |
| `download.ts` | Blob download, URL revoked immediately after click (Chromium keeps it) |

**Markdown rendering** (`ai-elements/message.tsx`, `md-blocks.tsx`, `transcript-math.ts`, `md-nobreak.ts`, core math recovery)

- Pipeline: Streamdown with plugins CJK (+`remark-breaks` appended after GFM defaults), code (shiki), math (transcriptMath); rehype = sanitize→harden (modified: `allowedImagePrefixes: []`)→`rehypeGluePunctuation`→katex-appended-by-streamdown. Remend `htmlTags:false` (protects `$a<b$`). Raw HTML in model text sanitized by streamdown defaults; **remote images blocked** ("[Image blocked: alt]"); links unchanged (Electron intercepts externals §2.11).
- Modes: streaming (arriving part only: incomplete-Markdown repair on) vs static (completed: repair **off** — `[3, ∞)` must not become incomplete link; tool text additionally `repairMathForDisplay`). `transformMathDelimiters` converts legacy `\(…\)`/`\[…\]` in one linear scan (incomplete spans wait); native `$…$` inline / `$$` display is standard authoring. KaTeX output forced `output:"html"` with source retained as `data-tex` (copy affordance).
- Display recovery (`docs/tool-content-recovery.md`): display-only, never rewrites persisted args/answers. Supported: native code copied verbatim by source ranges; extra-encoded fences (one JSON-string layer decode-faithful); literal `\n` decode only with layout evidence (protects code/paths/`\nu`/`\nabla`); `$$` reframing; JSON-swallowed prefixes only when known KaTeX command (TAB+`ext`→`\text`); over-escaped commands/rows by consistent factor; unit control-spaces; doubled-percent in numerics. Historical answers joined by `answerForPresentation` (unambiguous/exact/bijection only; ambiguous keeps saved snapshot). GPUI port must port the recovery **functions** (pure text) 1:1 — they are renderer-independent.
- Melted chrome (globals.css §2.11 code/table rules): tables hug content (`width:fit-content`, prose size, full 1px border + row rules + column rules, horizontal scroll only past min-content); code blocks: no header, radius 12px, padding 6px shell / body 12×16px, tint = bg mix black **86%** dark / **96%** light + 1px border; inline code same well, `px-1.5 py-0.5` mono `--lh-ink-code`. Hover copy corner (24px, opacity 0→1 on named-group hover/focus-visible, check feedback **1500ms**, copies source: table→Markdown via streamdown data extraction, code→text, mermaid→chart source, math→raw TeX). Clipboard fallback: hidden-textarea `execCommand` when `clipboard.writeText` rejects.
- Inline atomicity: inline code/math never wrap — `inline-block` baseline-first, `max-width:100%`, sideways scroll last resort; punctuation gluing (`rehypeGluePunctuation` class `lh-nobreak`) keeps trailing punctuation on the span's line; KaTeX glyph room via ±0.5em/0.2em padding-margin cancel. Display math scrolls horizontally (`overflow-x:auto`). Math in option labels never scrolls in own label (cap `calc(100%+0.4em)`).
- Blockquotes/alerts/lists via `mdComponents` overrides; lists indent 24px (`pl` 1.5rem); headings weight token (default 900); strong/b = `--lh-ink-strong` + 700; em/i = `--lh-ink-italic`; prose container `.lh-prose` (font/size/leading tokens §2.11).
- `QuestionPreview`, `PassiveMarkdown` (no HTML/images/embeds, https-only links resolved against pinned base, code still highlighted-but-passive), `CatalogReadmeMarkdown` (allowlisted static GitHub subset, https-only href/src, image budget, width ≤4096), `HostMarkdown` (display-only full pipeline incl. math recovery + static image fallback "Image not available") — four distinct security profiles; GPUI must keep them distinct (§3.3).
- Mermaid fences: app-owned renderer `renderMermaid` (pele → SVG string, tempml math): options pinned (fontSize 16, images/links false, `%%{init}%%` ignored, house `--pele-*` tokens so theme changes need no re-render, TeX inline-compact `displayMode:false maxSize:[25,300] trust:false`, invalid TeX → literal). Incomplete fence while streaming → spinner skeleton (no doomed parse). Holder cap in em = naturalWidth/16 so diagrams track prose size & shrink to column. Hover Copy + Expand (session overlay). Error → `MermaidError` card + Retry. SSR measurer fixed formula (`chars·size·0.55`) for byte-identical hydration; live measurer = Canvas + hidden probe. Math inside diagrams uses `<foreignObject>` + OS MATH fonts — **not portable to resvg** (same limitation in GPUI raster path, §3.3).

**Graph canvas components** — §2.5 (renderer, chrome, settings, detail, context menu, folder filter). `cluster-geometry.ts`: `Pt`, `clusterHue(id)` stable hue derivation.

**Dialog/interaction primitives** (`interaction-layers.tsx` 486L, `host-dialog.tsx`, `menu-shell.tsx`, `popover-dismiss.ts`, `backdrop-dismiss.ts`, `ui/tooltip.tsx`, `ui/hint.tsx`, `overlay-scroll.tsx`)

- Layer stack: kinds modal|popup|view; owner tree; order = registration index (integer ranks assigned declaratively, z = 100+order); eligibility: only layers belonging to the active modal are eligible; a top popup blocks covered fields from shortcuts/field-cycle (anchor-origin exception only for its own control).
- Escape ownership is **snapshotted at event start** (WeakMap per event): leaf handlers (focused editors) run first and may claim; document-level dispatch goes to the snapshot owner only; closing one layer never exposes the next to the same key; a refusing surface still consumes; `CloseOutcome = closed|blocked|handled-without-closing|pending`; `popTo` is one bounded top-down traversal (stop at first non-closed; no spin/queue/force).
- Opening leases: exclusive slot reservation (synchronous claim before mount; predecessor must close first; superseded intent/generation/focus-revision checks; detached-hook reconnect only for exact same effect owner+root+counters). Stale async opens can never activate.
- Focus: explicit target > first eligible editable (text/search/email/url/tel/password/number/textarea/contenteditable) > heading (`tabindex=-1` set) > boundary frame (never the close button). Eligibility excludes disabled/readonly/hidden/inert/aria-hidden/display:none ancestors. Return: exact opener if still eligible + generation+focus-revision unchanged, else fallback, else active surface's initial-focus policy. `FocusScope loop={false}` (no boundary looping), `hideOthers` + `inert` on covered modals.
- Native Tab is **prevented globally** (capture, no stopPropagation) — no browser traversal anywhere incl. dialogs (§2.11).
- MenuShell: portal into owner's popup host (unclipped); geometry `computeMenuPlacement`: gap 4, edge 8, cap `min(60vh, side room)` floor 96px (overflow edge instead of crushing); flip only if preferred side can't show content AND other side roomier; re-place on capture scroll + resize (rAF-throttled); hidden first pass measures `scrollHeight`. Focus once on open: search input if present else body (tabindex −1). No-search arrow machine: ↑/↓ wrap among enabled buttons, Home/End ends, native Enter activates; search menus: clamped walk in input. Announces `lh:menu-open/close` (Settings scroll lock counts them). Z = 100+order.
- PopoverDismiss: pointerdown outside root(panel+trigger) closes; two dropdowns can never coexist via sibling click (first closes on pointerdown, sibling click opens).
- BackdropDismiss: press AND release must land on backdrop element itself (primary, button 0), capture-phase observation, pointer capture released — synthesized clicks from inside never dismiss.
- Tooltip (`TOOLTIP_DELAY_MS=500`, skip-delay warm window 300ms): cold hover 500ms, keyboard focus instant, warm re-hover instant; passive — never an interaction layer, never intercepts Esc; rides owner's modal. `Hint` = label + live binding suffix `"{label} ({binding})"` (override-aware).
- OverlayScrollArea: native bar hidden; overlay thumb `w-1.5` right-0.5, min-thumb 24px, proportion `client²/scrollHeight`, visible on scroll/hover/drag, linger **900ms** fade (300ms transition), draggable; ResizeObserver+MutationObserver-of-children re-measure. Global law: classic scrollbars consume width inside existing inset (padding reduced by actual occupied width); overlay bars consume none (§2.11 scroll geometry).
- UI primitives (`components/ui/**`): Button (variants default/destructive/outline/secondary/ghost/link/custom; sizes xs h-6, sm h-8, default h-9, lg h-10, icon 36, icon-xs 24, icon-sm 32, icon-lg 40; focus ring 3px ring/50 — note global outline:none law §2.11 overrides the *browser* ring, component rings still draw where classed; `custom` variant = per-state CSS colors `--button-custom-*` for plugins), Input/Textarea (field-sizing-content, min-h-16 textarea), Collapsible (Radix), Separator, StatusBadge (15% color-mix tint), ButtonGroup, GlyphMark, Hint, Tooltip.

**Plugin surfaces** (`plugin-manager.ts` 745L, `plugin-ui-host.tsx` 365L, `plugin-surfaces.tsx`, `plugin-surface-shell.tsx`, `plugin-chrome.tsx`, `plugin-renderers.tsx`, `plugin-question/problem-dock.tsx`, `plugin-composer.tsx`, `plugin-model-picker.tsx`, `plugin-knowledge-picker.tsx`, `plugin-tree.tsx`, `plugin-settings-rows.tsx`, `plugin-shortcuts.tsx`, `plugin-submission-runner.ts`, `plugins.tsx`)

- Host lifecycle: one `PluginsProvider` per window; external loader via native dynamic import (`/plugin-loader.js` script → `window.__lhImportPlugin`), never eval/bundled. Re-enable awaits previous frontend cleanup **per plugin**; `plugins-changed` announces availability; `plugin-message` is plugin-scoped non-durable JSON; resync rereads availability + lets views reread backend truth. Disabled by default; community restricted-mode is a hard fence (explicit false fences execution before refetch).
- Mount points (host `ctx.ui`, all controlled HTMLElement+cleanup or AbortSignal contracts): model picker, thinking picker, knowledge picker, composer, standard composer, dictation, button (icon = raw SVG string validated; iconOnly requires nonblank label+icon; colors validated per-slot CSS colors incl. hover/active/focusVisible.ring/disabled), badge (color must support 15% tint), settings rows, markdown (HostMarkdown), tree (validated shape; `cells` content records exempt from callback protection), worker result, menu (`w-56`, items keyed), dialog, surface. Props are **protected**: `on*` callbacks resolve from latest controlled props at call time; array items keep identity by `key` (stale removed-row callbacks can never fire successors); disposed scopes no-op.
- Placements: sidebar (grid §2.4), graph rail (left column `w-[3.25rem]`, 36px icon buttons, top offsets per sidebar/filter/none), top-bar (session + plugin-view, measured fit + overflow menu §2.3). Disabled predicate exceptions = disabled (broken plugin can't break chrome).
- Surfaces: page-body bounds incl. inputs, **not** top bar/sidebar; covered bodies stay mounted (inert + aria-hidden reconciled per foreground view); paint rank shared integer with owned popups; focus entry = remembered element > `[data-plugin-initial-focus]` > first editable > heading > frame; return-focus only if still top layer at disposal. `background: dimmed|opaque` only.
- Question/problem docks: host chrome (dock shell, thinking field, dictation claim, keyboard suppression while plugin editor focused/composing, submission runner) stays host-owned; renderer owns controlled editor + optional header/footer slots. Unavailable/unreadable → host text states in dock ("Preparing question…" syncing / "Question unavailable" + Dismiss when ready). Submission interception: prepare reserves original target before awaits, finalizes dictation for that target only, rechecks ownership/model epoch/surface without retargeting; ack callback = best-effort API acceptance, not durability; cancel/failure retains drafts + pending plugin material. Builtin renderers keep precedence; plugin code-block language `mermaid` reserved; tool renderer fallback = readable native text.
- Plugin view page: TopBar serif title = view name (else plugin name), plugin top-bar actions, settings gear → plugin settings section, scroll body with mount point; unavailable lines verbatim: "Plugin is not installed." / "This plugin is disabled." / "This plugin view is not available." + "Back to home".
- Shortcuts: plugin actions join the keymap store (`plugin:{id}:{action}` bindings; core bindings protected from plugin defaults; user collisions refused — see §2.11 missings: `resolvePluginShortcuts`/`isPluginShortcutBinding` in core `plugin-shortcuts.ts` *(semantics verified via keyboard-section comments/docs; exact collision algorithm in 05)*).

**Remaining components** (grouped contracts not above)

| File | Contract |
|---|---|
| `abort-turn-dialog.tsx` | §2.9 |
| `activity-dock.tsx` | §2.4 |
| `ai-elements/conversation.tsx` | `StickToBottom` wrapper: `initial="smooth" resize="smooth" role=log`; content `gap-8 p-4`; scroll button bottom-4 center (session moves it into dock overlay); `ConversationDownload` (messages→markdown blob) exists but session export goes via route (§2.4) |
| `ai-elements/message.tsx` | §2.3/2.10; `MessageBranch*` components are defined only in `components/ai-elements/message.tsx` with zero usages elsewhere — do not port |
| `ai-elements/shimmer.tsx` | Motion text shimmer: gradient sweep `--spread = len·2px` (default spread 2, duration default 2s; usages pass 1), bg-size 250%, linear infinite — GPU text-clip animation; note `shimmer.tsx` currently has no `prefers-reduced-motion` guard, whereas GPUI port should honor reduced motion via `gpui-base` motion policy |
| `braille-spinner.tsx` | 10 frames (⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏ exact bitmaps), 80ms/frame, 800ms cycle, h-3 (12px), r=0.8 dots in 4×8 viewBox; static frame 0 under SSR/reduced-motion/print; the **only** working indicator app-wide |
| `chain-navigation.ts`/`tree-navigation.ts` | §2.5 pure sibling-nav algorithm (parent-index computation; ↑/↓ siblings, ← parent+collapse, → expand/first-child) |
| `cluster-geometry.ts` | `clusterHue(id)` stable hash→hue; `Pt` |
| `compaction-divider.tsx` | §2.3 inert dividers (summary never rendered) |
| `confidence-rail.tsx` | §2.10 question |
| `delete-*.tsx` | §2.9 |
| `dictation-language.tsx`/`-preference.ts` | §2.6/2.10 language store (single-flight, revision-guarded, `lh:settings-saved "dictation"`-adjacent signal) |
| `dock-height/morph/switch/state-key.ts` | §2.3 dock machine (stateKey = mode+ownsDock+expanded; reading-position capture/restore across variant switches) |
| `enter-submits.ts` | Window Enter submits dock when: not typing surface, no modifiers, not IME-composing, plugin-question not suppressing, scope eligible; buttons keep native Enter iff `:focus-visible` (keyboard) OR inside open overlay (`[data-lh-menu]`, radix popper, menu/dialog role) — pointer-clicked transcript buttons submit instead. Guarded `:focus-visible` match (linkedom-safe) |
| `extraction-coverage.tsx` | §2.3 ring + §2.4 menu block; fetch failure → render nothing (never fake zero); overlapping reads coalesce to one trailing refresh |
| `field-cycle.ts` | Tab chain gathered live at event time (fields mount/unmount): session order reading-thinking → active dock fields → composer; home topic alone; draft composer alone (`components/new-session.tsx:127` calls `useFieldCycle(cycleComposer)`) |
| `file-path-drop-zone.tsx` | §2.10 composer |
| `focus-hygiene.ts` | `blurAfterPointerClick`: pointer-activated toggles blur so next Enter submits, never re-toggles |
| `graph-context-card.tsx` | §2.3 collapsed dashed card |
| `graph-folder-filter.tsx` | §2.5 |
| `host-content-root.tsx` | Content-root element context for portals/drop-zone (GPUI: layout slot equivalent) |
| `jobs-context.ts` | Chat jobs feed context for dispatch cards (`GET /api/jobs?chatId=`) |
| `lh-mark.tsx` | §2.10 shell |
| `malformed-question.tsx` | §2.3 |
| `model-catalog.ts` | Shared catalog hook: fetch once, `refreshRemoteModelCatalog`, failure constant; consumers: pickers, setup, agent section |
| `notes-import*.ts(x)` | §2.5 |
| `opening-prompt.ts` | sessionStorage stash `{text, ...}` per chat, consumed once; failures leave draft (constant `OPENING_PROMPT_FAILURE` shown by home/draft/chat) |
| `overlay-scroll.tsx` | §2.10 primitives |
| `pan-zoom.ts` | §2.10 plan geometry constants (ZOOM_MAX 4, FIT_PAD 16, FIT_ZOOM_MAX 1.5, fit floor semantics) |
| `phase-divider.tsx` | §2.3 |
| `plugin-*.ts(x)` (above) | host surfaces |
| `plugins.tsx` | §2.10; `PluginMountPoint` = plugin-owned DOM subtree, React owns frame+error only |
| `popover-dismiss.ts`, `backdrop-dismiss.ts` | §2.10 |
| `reading-thinking.tsx` | §2.10 thinking |
| `selection-*.ts(x)` | §2.10 citations |
| `server-events.tsx` | §2.11 events (hub, latest-ref callbacks, snapshot dispatch, error isolation per listener) |
| `session-core.ts` (1304L) | §3.2 state machine port target (pure, fetch-injectable) |
| `session-find-dom.ts` | Range enumeration over text nodes (visible text only) + identity (container+offsets) for highlight stability |
| `session-overlay.tsx` | §2.10 overlays; `chartSize` (viewBox → w/h attrs → 600×400 fallback); `useChartFont` (computed stack + fonts.ready/loadingdone epoch + attribute observer) |
| `session-view-readers.ts` | `ViewReaderRef<T>` {current, changed} — private click-time snapshot of dock input for plugin action contexts (no draft save, no dictation flush) |
| `session.ts` | React adapter over SessionModel (re-render on change, projectView) |
| `settings-signal.ts` | `lh:settings-saved {section}` bus: models/keys/appearance/agent/graph/compaction re-reads across surfaces |
| `setup-cta.tsx` | §2.7 |
| `side-thread*.ts(x)` | §2.8 |
| `source-directory.ts` | §2.5 shared org read (serialized writes, ack never installed: fresh GET; failure keeps last good) |
| `source-folder-tree.tsx` | §2.5 tree rendering + drag rows + `EditableSourceName` (Enter/blur commit guarded once, Esc cancel, select-all on edit) |
| `start-session.ts` | `SessionStarter.start`: create-or-reuse on unchanged retry (settings identity = strong-slot JSON), stash prompt, return `/chat/<id>?prompt=` target |
| `startup-message.tsx` | §2.9 |
| `stats-bar.tsx` | §2.3 |
| `thinking-default.ts` | §2.3 level resolution (`DEFAULT_THINKING_ORDER` from core, labels lowercase verbatim) |
| `top-bar.tsx` | §2.10 shell |
| `transcript-math.ts` | §2.10 math plugin (source retention) |
| `transcript-rows.ts` | `isSubagentSteer`, `newestLearnerTurnFrom` (content-visibility cutoff) |
| `tree-presentation.tsx` | §2.5 row layouts (indent law, guides, `TreeHeader` sticky `bg-background/80 backdrop-blur border-b/60`, disclosure 14×20px) |
| `update-banner.tsx` | §2.9 |
| `usage-format.ts` | `formatUsd` (2dp trim), `formatTokens`, `planCostLabel` (subscription labels), `prettyModel`, `splitQualified` |
| `use-question-layout.ts` | Probe host lifecycle: offscreen clone measurement, cache by question id + font key, ResizeObserver/content-fingerprint invalidation, fonts-loaded re-solve |
| `use-side-thread.ts` | §2.8 reducer (open/snapshot/start/accepted/text/error/done/mode/close) |

**`lib/**`**

- `notes-import-limits.ts`: §2.5 constants (25MiB, 26MiB, extensions, accept string, unsupported message, `validNotesPath`).
- `svg-image-source.ts`: §2.10 visual repairs (display-only; stored/downloads untouched).
- `bounded-form-data.ts`: server-side multipart byte cap enforcer (`FormBodyLimitError` + `readBoundedFormData(request, maxBytes, signal?)`, `lib/bounded-form-data.ts:2-35`; UI contract = §2.5 limits).
- `utils.ts`: `cn()` (clsx + tailwind-merge) — irrelevant in GPUI except as porting note: class-conflict merging has no equivalent need.

### 2.11 Cross-cutting contracts

**Keyboard** (`docs/keyboard.md`, `src/core/keyboard.ts`, `components/keyboard-shortcuts.tsx`)

Default registry (binding strings normalized `mod,alt,shift,key`; mod = ⌘ or Ctrl, both accepted everywhere):

| Action | Default | Scope |
|---|---|---|
| toggle-dictation | Mod+D | global |
| open-settings | Mod+, | global |
| open-model-picker | Mod+K | global |
| cycle-thinking | Shift+Tab | global |
| toggle-sidebar | Mod+B | global |
| sessions-search | Mod+Shift+F | global |
| jump-graph | Mod+G | global (→ `/`) |
| new-session | Mod+N | global (→ `/chat/new`) |
| rename-session | F2 | chat |
| toggle-user-thinking | Mod+T | chat |
| toggle-why | Mod+Y | chat |
| toggle-agent-thinking | *(unbound)* | chat |
| toggle-question-thread | Mod+J | chat (claims chord, suppresses browser Downloads) |
| find | Mod+F | surface (session Find / graph search / chains search) |
| cheat-sheet | `?` | global (bare: never while typing) |

Display-only (surface-owned, never dispatched, never rebindable):
question-focus Tab, question-next-row ↓, question-prev-row ↑, question-pick-row
Space, question-submit Enter. (Retired: Alt+↑/↓/↵ session cycle; model-menu
walk/pick display entries.)

Dispatcher law (single window keydown, bubble-last): plugin-question suppression
/ IME composing first; Tab handled before registry; Esc handled by layer
snapshot (below); registry match via `eventBinding` (override-aware map read
per event). Typing-surface guard: only mod/alt combos fire (bare keys incl. `?`
type). Surface actions with no mounted surface no-op via window events
(`lh:kbd-<action>` composed through the one `kbdEventForAction` helper — the
⌘B mismatch bug class is structurally banned; GPUI must keep one spelling
source). Mod+Y on chat: if a surface consumes (cancelable event) it's claimed,
else composer redo (Mod+Shift+Z) loses Mod+Y while Why is bound there —
rebinding Why frees it. Focused-plugin shortcut claims run before core for
dictation/thinking; core dictation never steals from ineligible scopes.

Layout normalization: with Mod/Ctrl/Alt held, a single non-ASCII char falls
back to physical `KeyA–Z`/`Comma` code (Russian Ctrl+`л`@KeyK → Mod+K, ⌘+`б`@
Comma → Mod+,; Option+K `˚`@KeyK → alt+k). ASCII follows reported char (AZERTY
`q`@KeyA stays mod+q). Dead keys/named keys unchanged; not an OS/IME guarantee.

Tab law (no native traversal anywhere): plain Tab → `lh:kbd-cycle-fields`
(surface chain, forward wrap; from outside chain → first field; expanded select
dock claims rows↔thinking at document level and stops this). Shift+Tab →
thinking-level cycle (even while typing; also plugin-claimable first).
Connection dialogs may own a private Tab trap (their fields only).

Esc law: snapshot owner first (leaf editor claims at element; surfaced layers
claim at document). Unconsumed fallback order: dictation cancel (discard
transcript) → chat abort-confirm (question→problem→turn per `escAbortTarget`:
abortAsk itself null → side-thread → mermaid → plan → setup → question →
problem → busy-turn). Sidebar search Esc: leave field, keep query (claimed).
Settings field Esc: commit-valid-and-leave (above). Rename Esc: discard
(claimed). Other… Esc: leave input, keep selection. Find Esc: close+clear+
restore. Menus: close (search menus keep query semantics per surface).
One physical Esc = at most one action, captured-owner-only even if it closes.

Enter law: composer/answer/thinking fields Enter=submit, Shift+Enter=newline,
Mod+Enter=submit (single-line Other…: every Enter submits). Practice needs
non-empty thinking; questions need an answer; compaction disables. Plain Enter
outside typing surfaces submits active question/practice or advances pause
(`useEnterSubmits` button rules §2.10); closed teach check: Enter opens it
(reading field + dock listener, dictation finished first). Search/menu fields
own Enter; Find Enter/Shift+Enter navigate matches, never submit. Keyboard-
focused/menu buttons keep native Enter activation.

Question-dock keys, chains keys, session-search keys, menu walks, Find keys:
§2.5/2.10/2.3 above (all port verbatim).

**Dialog/overlay contract** (`docs/dialog-overlay-contract.md`) — summarized in
§2.9/2.10; additional invariants: parents stay painted+mounted under children
(never `display:none`; state/scroll retained); only active modal + owned
children get interaction/a11y (others inert + aria-hidden); nested-scroll
isolation (`RemoveScroll`); covered fields can't submit/dictate/steal focus;
paint order ≠ lifetime ownership (unloading a plugin below Settings doesn't
destroy Settings); close outcomes distinguish closed/blocked/handled/pending
and pending never authorizes deferred `popTo` traversal; settings commit
outcomes (accepted/validation-rejected/blocked/persistence-failure) with
revision tickets; native number inputs keep steppers + `badInput` (incomplete
tokens ≠ empty). Scroll-geometry law: quiet transient bars never change content
width/padding asymmetry; fixed headers stay aligned with scrolling content;
panes reach intended surface edges. Surface families table in §2.9 is normative
(modal / anchored popup / content-area view / inline-noninteractive).

**Themes & appearance tokens** (`docs/themes.md`, `src/core/themes.ts`,
`app/globals.css`, `settings/appearance.tsx`)

- 12 colors (order background, accent, surface, bold, border, italic, text,
  code, textMuted, error, success, warning) → CSS vars via `themeVars`:
  background/foreground(=text)/card+popover+secondary+muted(=surface)/
  muted-foreground(=textMuted)/primary(=text)/primary-foreground(=background)/
  accent(**hover surface** = surface shifted ±14 per channel, dark +14 /
  light −14)/border=input/ring+lh-accent(=accent)/lh-line-strong(=text)/
  lh-ink-strong(=bold)/lh-ink-italic(=italic)/lh-ink-code(=code)/
  lh-error/success/warning. Default theme literals in globals.css are pinned
  equal to `themeVars(DEFAULT)` by tests.
- Mode: `dark|light` class on html + `color-scheme`; light rules after dark
  (equal specificity, later wins). Native window bg follows effective
  background incl. overrides; native control symbols pick contrasting ink by
  WCAG luminance (Electron `chromeColors`: `#e5e5e5` vs `#1a1a1a`); Mermaid
  follows mode; generated figures keep own colors + invert control; plugins
  using CSS tokens inherit, plugin palettes untouched.
- Type ladder (globals.css, components must not invent sizes): xs 11/1.4,
  sm 12.5/1.4, base 14/1.45, lg 16/1.45 (reading size `--lh-prose-size`
  default 16px, leading 1.5), xl 20/1.4, 2xl 25/1.3, 3xl 32/1.25. Radii
  4/8/12/16 (sm/md/lg/xl), base radius 8px. Spacing base 4px.
- Fonts: chrome/code = JetBrains Mono (`--font-ui/--font-mono`); prose =
  Source Sans 3 default (`--font-prose` runtime var, user-overridable family);
  titles = CMU Serif (`--font-title`, weight 900 request; serif toggle swaps
  to prose var). Bundled reading font map: only "JetBrains Mono" bundled.
  Input leading 1.25 (`lh-input`) vs prose 1.5 (caret law). Heading weight
  token default 900.
- Focus law: `*:focus/:focus-visible { outline:none }` app-wide (no-ring law) —
  surfaces carry hover/active/selected affordances; dock keyboard walk uses
  its own ring utilities. (GPUI: no focus rings by default; replicate walk
  highlights explicitly.)

**Electron chrome, zoom, native menus, permissions** (`electron/main.cjs` 870L,
`preload.cjs`, `appearance-chrome.cjs`, `attachment-picker.cjs`, `desktop-api.cjs`)

- Window: 1440×900 default, min **640×600**, title "LearnHarness", shown on
  ready-to-show with native bg pre-filled (no white flash). macOS:
  `hiddenInset`, traffic lights at **{x:16, y:22.5}** (circles center on the
  60px band's pill box center 29.25). Win/Linux: `hidden` title bar +
  `titleBarOverlay` (native min/max/close right, OS compact height — **not**
  forced to 60px), `autoHideMenuBar` (Alt reveals menu). Drag regions:
  app's 60px bands (`.lh-drag`, mask resolves by DOM order; native interactives
  auto-carve-out; manual `.lh-no-drag` only for clickable non-natives).
- Gutters (physical-constant under zoom): macOS lights width **92px** height
  **60px**, wordmark starts 80px (5rem) via `padding-left: 92px/--lh-zoom`;
  closed-toggle same; picker clearance = `0.75rem + max(0, 92/zoom − headerLeft)`;
  closed graph rail top `max(2.75rem, 44px/zoom)`. Win/Linux: WCO gutter from
  `env(titlebar-area-*)`: right reserve `0.75rem + (100vw − areaX − areaWidth)`,
  floating elements additional `0.5rem`, max-width `100% − 5.5rem − reserve`.
- Zoom: owned ladder **[0.75, 0.9, 1, 1.1, 1.25, 1.5, 1.75, 2]** via
  Mod+=/+/−/0 (menu accelerators *and* `before-input-event` fallback — exactly
  one applies per press), clamped [0.75, 2]; factor pushed as `lh:zoom` on
  every change + did-finish-load; renderer publishes `--lh-zoom` (default 1).
  Note: known drift — band content centers move vs fixed lights at large
  factors (accepted; Electron has no runtime light repositioning).
- Native menu: app menu (About / Check for Updates… / separator / Hide /
  Hide Others / Quit), Edit (undo/redo/cut/copy/paste/selectAll — required for
  macOS ⌘C/V/A in renderer), View (Reload, Toggle DevTools, Actual Size
  Mod+0, Zoom In Mod+Plus, Zoom Out Mod+−, Toggle Fullscreen), Window menu.
  Check-for-updates focuses window + opens Settings→General (buffered across
  reload/reopen via preload pending slot).
- Appearance sync: main reads record+custom theme **before first window**
  (`readAppearance`: preset table pinned to core catalog; invalid custom =
  Default), sets `nativeTheme.themeSource` (light→"light", dark→"system"),
  repaints bg + Win/Linux overlay on every renderer report (`lh:appearance`).
  Symbol ink by luminance contrast of effective bg incl. overrides.
- Security posture GPUI must match or exceed: contextIsolation+sandbox,
  deny-by-default permissions (only `media`, `clipboard-sanitized-write`,
  `local-fonts`, own loopback origin only), navigation pinned to app origin,
  window.open denied → external only http/https/mailto via OS browser (other
  schemes dropped, scheme logged), preload exposes only explicit bridge
  (`platform`, `getPathForFile`, `chooseAttachmentFolder`, `openPluginsFolder`,
  subscription/chatgpt controls, `expandWindow`, `setAppearance`, zoom get/on,
  update get/check/install/on, `onOpenSettings`, startup-message take/dismiss),
  desktop API secret header only on own-origin `/api` main-frame requests.
- Attachment picker IPC: trusted-sender + window checks; directory-only dialog
  (`openDirectory`), returns path or null, no enumeration/grant.
- Single instance (second launch focuses/restores); macOS window-all-closed
  keeps app resident (activate recreates); dev shell uses `-dev` userData and
  30s dev-server readiness budget (exit 1 on timeout, conditions in
  `dev-server-readiness.cjs`); packaged server child killed SIGTERM→SIGKILL
  after 3s on quit paths, before update install.
- Auto-update: packaged only (dev = "disabled" status), startup + every
  **24h**, silent download, install-on-quit, banner Restart kills server
  first; `general.autoUpdate === false` is the only opt-out (absent/corrupt =
  on, re-read per check); failures are logged, never gating; status snapshot
  with monotonic revision (`idle|checking|downloading|up-to-date|downloaded|
  error|disabled`).

**Animation / motion** (complete timing inventory)

| Motion | Timing |
|---|---|
| Braille spinner | 800ms cycle, 80ms/frame, 10 frames (compositor opacity; reduced-motion static) |
| Shimmer (thinking/evaluating/tool labels) | linear sweep, duration 1s in usages (component default 2s), spread = 2px/char |
| Dock variant swap | 120ms fade+rise 6px, `cubic-bezier(0.2,0.8,0.2,1)` |
| Dock height morph | 120ms same easing, ε1px, retarget-on-opening only |
| Dock width morph | 120ms same easing, painted-widths only |
| Dock fold content fade | 160ms fade+rise 6px |
| Conversation stick catch-up | library smooth (initial/resize smooth; session mounts `initial="instant"`) |
| Sidebar slide | width/margin/opacity 200ms (post-mount gate) |
| Settings/dialog pop | 150ms ease-out, opacity + scale .98→1 |
| Card enter (`lh-card-enter`) | 120ms ease-out, fade + translateY 4px, mount-only |
| Graph chrome fade-in | 200ms ease-out fade, mount-once |
| Hover halo (graph) | 180ms opacity to 0.3 |
| Wheel zoom glide (graph) | τ=45ms exponential (~250ms/notch) |
| Plan/mermaid focus settle | transform 180ms ease-out, opacity 160ms ease-out (off while panning/pre-fit) |
| Plan marginalia fade | filter+opacity 300ms ease-out (blur-md↔0) |
| Tooltip | delay 500ms, warm skip 300ms, content fade+zoom-95+slide 2 (Radix) |
| Overlay scrollbar | linger 900ms, fade 300ms |
| Mode/menu hovers etc. | `transition-colors` (Tailwind default ~150ms *(verify exact)*) |
| Copy-corner check | hold 1500ms |
| Side mic bars | height transition 75ms |
| Spinner (plain CSS `animate-spin` Loader2) | Tailwind 1s linear infinite (pipeline pills, dictation stopping) |
| Reduced motion | braille static frame 0; `settings-dialog-pop`, `lh-card-enter`, `graph-chrome-fade-in` appear instantly (`app/globals.css:645,669,693,834`); side bars `transition-none`. Verified `shimmer.tsx` and Tailwind `animate-spin` have no reduced-motion rules in TS; GPUI port should still gate them via `gpui-base`'s OS reduced-motion preference (`ashpd` / `NSWorkspace` / `SystemParametersInfoW`) |

**Scroll & stick-to-bottom** (`use-stick-to-bottom`, `conversation.tsx`, chat dock)

- One scroller per session view; content grows upward-anchored: at bottom,
  follow (smooth catch-up on resize/growth); leaving bottom releases follow
  (scroll button appears, dock fold machine §2.3 takes over). `initial` =
  "instant" for session mounts (no animation into place), "smooth" default
  elsewhere. New-question arrival at bottom suppresses fold for the reveal
  scroll (intent 2000ms). Growth/resize mutes 400ms (§2.3). Dock overlay wheel
  forwarding (§2.3). Transcript tail spacer keeps content clear (§2.3).
  Older rows `content-visibility` (§2.3). GPUI: `MessageScroller`-class
  behavior needed (stick flag, jump-to-latest, programmatic scroll with
  instant/smooth, scroll-margin for hash arrival, inner-scroller chaining) —
  gpui-component provides `MessageScroller` / `MessageScrollerState` (wraps GPUI `ListState` with `FollowMode`, `is_following_tail()`, `is_scrolled_up()`, `scroll_to_end()`, `scroll_to_item()`, `scroll_to_offset()`, `remeasure_items()` — spike must verify exact bottom-distance pixels for `COLLAPSE_DIST=96` / `EXPAND_DIST=16` and growth-mute timing).

### 2.12 Live-turn / backend-visible UI contract (consume-side only)

Full lifecycle is 03's; the UI half that must not regress:

- `SessionModel` (pure, fetch-injectable — port structure 1:1, §3.2): base
  (server canon) + tail (optimistic + live). Status `ready|submitted|
  streaming|error`; `evaluating` = submitted with grading owner.
  `TURN_POLL_MS=500`, `TURN_WAIT_MAX_MS=30000` for 409 identity-retry (same
  body re-POSTed; plugin answers excluded — explicit retry only).
- Send flow: optimistic appends first (local `c_` ids; text/thinking/next/
  answer-result shapes mirror server write-ahead), POST `/api/chat` ack (not
  abortable by view teardown), drain ack, attach via reattach stream
  (`GET /api/chats/:id/stream`, refetch-record-first, atomic swap). One live
  view connection per page.
- Wire events applied by `applyWireEvent` returning "did view work":
  `error` (banner, no flip), `agent_start` (clears error, no flip),
  `message_start/update/end` (assistant slot-replace by remembered id — pi
  partials have no id until persist; non-assistant markers upsert by id),
  `tool_execution_end` (execution layer), `turn_end` (toolResults appended),
  others no-op. First **acted** event flips submitted→streaming (placeholder
  covers provider-connect gap). `turn-settled` terminal (stream route only)
  → reconcile → ready → settle hook. `[DONE]` SSE terminator; stream drop →
  exactly one read-only recovery (refetch + replay same turn, never resend
  input); second failure → error banner `STREAM_DROPPED`.
- Adoption: replace (idle settle) vs append-only (mid-turn; base must be
  prefix, absorbed `c_` entries dropped by role+content/toolCallId/marker
  identity); canonical read tickets/epochs (stale GETs return undefined,
  never queued); image-bearing posts defer adoption until ack (preview
  retired on failure, canonical read-only reconcile, drafts never cleared by
  reads). `reconciliation: ready|syncing|failed` gates sends; failed shows
  dock alert + Retry syncing. `continueIfOwed` only when ready, unblocked,
  no error, `needsContinuation(record)` — never retries failures.
- Steer: optimistic queue line (`steer_<localId>`), POST steer route; 409 →
  fallback plain text send (drop line); drain upserts real card by id.
  Dismissals (question/problem/plugin-question): optimistic marker/result,
  silent route persists, no wake; failure leaves record truth to win.
- Jobs feed: chat polls `GET /api/jobs?chatId=` (initial + on events with
  debounce in chat layer), settles call `syncFromServer` (record + stats).
  Adoption windows at 400/1000/2000ms after turn start (server-settle race).
- Window notifications (`/api/events`, `SERVER_EVENT_TYPES`): turn-started,
  turn-settled, jobs-changed, activity-changed, chats-changed,
  sources-changed, subscriptions-changed, record-changed, compaction-changed
  {running}, side-chats-changed, plugins-changed {communityEnabled?},
  plugin-message {pluginId, topic, data?}. Contract: notify→fetch canonical;
  no durable replay; reconnect/resync refetches; one EventSource per window
  (GPUI: one long-lived subscription + resync on reconnect — §3.2).
  Compaction-changed `running` gates composer/dock submits live.
- Same-tab instant events (not on the wire vocabulary): `lh:turn-state`
  {id,running}, `lh:chat-renamed` {id,title}, `lh:source-renamed`,
  `lh:graph-revision` {graphRevision}, `lh:settings-saved` {section},
  `lh:open-plugin-settings`, keyboard `lh:kbd-*`, menu open/close counts,
  `lh:keymap-changed`. GPUI internalizes these as typed bus messages (§3.2)
  but must preserve their ordering guarantees (local instant beats fetch).

---

## 3. Rust design

### 3.1 Fixed stack: GPUI + `gpui-kit` 0.12.0

**Owner decision (fixed):** the frontend stack is **GPUI + `gpui-kit` 0.12.0**
(`https://github.com/longbridge/gpui-kit`, Apache-2.0, used in production in
Longbridge Pro).

Verified workspace crates in `longbridge/gpui-kit` (`Cargo.toml`, `v0.12.0`,
Rust edition 2024):

| Crate (`crates/*`) | Published version | Role in LearnHarness |
|---|---|---|
| `gpui-kit` (`crates/kit`) | `0.12.0` | Umbrella dependency: unifies GPUI backend (`gpui-pre =0.3.15` default, or optional `gpui-fast 0.1.20`), `gpui-base`, `gpui-component`, and `gpui-kit-assets`. Also provides platform selection (`gpui_kit::application()`, `gpui_kit::platform::linux(WindowingModes::X11 \| Wayland)`), resolving the upstream `gpui_platform` crates.io 404 (published under `gpui-pre-platform =0.3.15` / `gpui-fast-platform 0.1.20`). |
| `gpui-base` (`crates/base`) | `0.12.0` | Unstyled behavior, focus traps (`FocusTrapElement`), `Root` overlay host, animation/motion (`Spring`, `Transition`), OS reduced-motion detection (`ashpd` XDG portal on Linux, `NSWorkspace` on macOS, `SystemParametersInfoW` on Windows), `VirtualList`, `TooltipDefaults`, `text` (`TextViewState`, `MarkdownPlugin`, `RangeHighlight`, `InlineElement`, `markdown = 1.0.0`), `input` (`InputBaseState`, `Rope`, `InlineToken`, `InputContent`), AccessKit accessibility, and `test-support`. |
| `gpui-component` (`crates/component`) | `0.12.0` | Styled shadcn-style widget suite (60+ modules) over `gpui-base`: `input` (`Input`, `Textarea`, `NumberInput`, `InputToken`), `dialog` (`Dialog`, `AlertDialog`), `sheet` (`Sheet`), `popover` (`Popover`), `menu` (`PopupMenu`, `DropdownMenu`, `ContextMenu`, `AppMenuBar`), `native_menu`, `tooltip` (`Tooltip`), `kbd` (`Kbd`), `notification` (`Notification`), `alert` (`Alert`), `dock` (`DockArea`, `Panel`), `resizable` (`ResizablePanelGroup`, `h_resizable`, `v_resizable`), `tree` (`Tree`), `table` (`DataTable`), `searchable_list`, `select`, `combobox`, `checkbox`, `radio`, `switch`, `slider`, `collapsible`, `hover_card`, `text` (`TextView`), `message_scroller` (`MessageScroller`), `highlighter` (`syntect` + `two-face`, or `tree-sitter`), `shimmer` (`ShimmerText`), `spinner`, `skeleton`, `badge`, `tag`, `separator`, `scroll`, `title_bar` (`TitleBar`), `sidebar`, `setting`, `theme` (`Theme`, `ThemeColor`, `ActiveTheme`, `ThemeConfig`). |
| `gpui-webview` (`crates/webview`) | `0.12.0` | Official Wry (`0.57.3`) webview integration (`WebView`, `WebViewHandle`), with `gpui-fast` native window-composition overlay support on macOS (`WKWebView`) and Linux X11/XWayland (`WebKitGTK`). See §3.4. |
| `gpui-kit-assets` (`crates/assets`) | `0.12.0` | Bundled Lucide icon set (`IconName`); extend with LearnHarness's custom SVGs (`lh-mark`, `GlyphMark` ✓/✗, `InvertDiscIcon`). |
| `gpui-component-macros` (`crates/component-macros`) | `0.12.0` | `#[icon_named]` proc macros (transitive). |
| `gpui-fps` (`crates/fps`) | `0.12.0` | Dev-only FPS/frame instrumentation. |
| `gpui-shell` (`crates/shell`) | `0.12.0` | Kit JS extension runtime — **do not adopt** (conflicts with `05-plugins-and-themes.md` plugin host contract). |

**Backend feature policy (`gpui-fast` vs `gpui-pre`):**
- Enable `gpui-kit = { version = "0.12.0", default-features = false, features = ["gpui-fast", "syntect"] }` and `gpui-webview = { version = "0.12.0", default-features = false, features = ["gpui-fast"] }` (compile-time assertion in `gpui-webview/src/lib.rs` enforces both agree).
- `gpui-fast` (`0.1.20`) unlocks native window composition on macOS and Linux so GPUI menus, popovers, dialogs, and tooltips render **above** embedded webviews instead of being occluded by them; if `gpui-fast` surfaces any rendering regression in Milestone 0 spikes, toggling both crates back to `gpui-pre` (`=0.3.15`) is a 2-line `Cargo.toml` switch (falling back to hide-under-overlay on all platforms).
- **Layering rule:** use `gpui-component` directly wherever its semantics match LearnHarness (§3.8 table); drop to `gpui-base` or a custom GPUI `Element` wherever LearnHarness has bespoke invariants (dock fold/morph machine, interaction-layer Esc snapshots, Tab field-cycle, graph canvas, plan DAG, braille spinner). Never fork `gpui-kit`.

### 3.2 Proposed GPUI app structure & backend integration

Aligned with `07-architecture.md` (in-process `lh-server` library + thin optional `axum` `lh-http` adapter; Pi runs in a Node sidecar driven by `lh-pi-client` over NDJSON stdio, completely behind `lh-server`):

```
crates/
  lh-core/        pure domain types, themes, keyboard, render-settings, d3-force layout, view projection, recovery (01/02/04/07)
  lh-server/      in-process AppServices composition root: turns, jobs, extraction, side-chat, event bus (03/07)
  lh-ui-theme/    LearnHarness 12-color → gpui_component::ThemeColor adapter + LhThemeExt, fonts, motion tokens
  lh-ui-keys/     device-local keymap store, eventBinding normalization, GPUI Actions, cheat-sheet model
  lh-ui-layers/   snapshotted Esc layer stack (modal/popup/view), opening leases, focus-return, MenuShell placement
  lh-ui-md/       incomplete-Markdown repair, math recovery, 4 security profiles, TextView MarkdownPlugins, syntect theme
  lh-ui-math/     RaTeX (ratex-parser/layout/svg/render) math renderer + LRU cache + InlineElement adapter
  lh-ui-mermaid/  merman renderer + Theme v2 bridge + DrawList/SVG cache + pan/zoom overlay stage
  lh-ui-plan/     dagre 0.1.2 layout + GPUI PathBuilder curveBasis + status glow Element (in-chat/popup/marginalia)
  lh-ui-graph/    GraphRenderer GPUI Element + camera + tiny-skia blurred region bitmap over lh-core::layout
  lh-ui-chains/   Chains tree/VirtualList + sibling-nav + drag-org (shared with practice/plugin pickers)
  lh-ui-input/    PathInput (Input/Textarea + InlineToken chips), composer, question/practice/reading-thinking fields
  lh-ui-session/  SessionModel (1:1 port of session-core.ts), transcript MessageScroller, DockModel, artifacts, citations, find
  lh-ui-webview/  gpui-webview host for interactive demos (sandboxed iframe bridge) + deferred plugin HTML
  lh-ui-settings/ SettingsModel + Settings dialog (all tabs) + Setup dialog + community catalog browser
  lh-ui-home/     Home (graph & MinimalHome), NewSession draft, Sidebar, ActivityFeed
  lh-ui-side/     SideThreadModel + docked/floating 8-handle resizable companion
  lh-ui-plugin/   Native host-widget mounts for core plugins + deferred plugin UI surfaces (contract from 05)
  lh-app/         GPUI desktop binary: window chrome, zoom ladder, native menus, rfd/drop, cpal dictation capture (STT3a batch; STT3b streaming), updater
```

*(Note: `07-architecture.md` groups UI into `lh-app` at the top-level dependency diagram; splitting internal UI modules into small workspace crates or submodules under `crates/ui/*` keeps incremental builds fast and enforces AI-native boundaries while keeping `cargo nextest run --workspace --exclude lh-app` free of GPUI/WebView compile weight.)*

Entities and ownership (GPUI `Entity<T>`; single-writer per state):

| Entity | Owns | Notes |
|---|---|---|
| `AppState` (global) | appearance/theme (`LhThemeExt` synced into `gpui_component::Theme`), keymap overrides, sidebar pref + narrow flag, zoom factor, window chrome state | replaces CSS-var provider + `localStorage` reads; persisted via `01`'s stores |
| `ServerBus` | in-process `tokio::sync::broadcast` subscription to `lh-server` (12 `SERVER_EVENT_TYPES`), reconnect/resync for optional remote/HTTP mode, plus typed local instant bus (`turn-state`, `chat-renamed`, `source-renamed`, `graph-revision`, `settings-saved`, `kbd` intents) | preserves local-instant-beats-fetch ordering |
| `ActivityFeed` | jobs + extractions + plugin workers snapshot, 250ms trailing debounce, 1s elapsed tick (only while populated) | queries `AppServices::activity()` |
| `SidebarModel` | chats snapshot, fuzzy search query + walk, kind filter, folder tree, open folders, inline rename/create, context menu state | listens to `chats-changed`, `turn-state`, `compaction-changed`, local instants |
| `SessionModel` (per open chat) | **1:1 port of `session-core.ts`**: base + tail, status/evaluating/reconciliation, drafts (question/plugin/practice/side), steer queue, executions, canonical tickets/epochs, image-preview deferral | pure Rust struct + injectable `SessionTransport` trait (`InProcessTransport` over `lh-server` in desktop, `HttpTransport` for tests/remote); GPUI entity wraps and calls `cx.notify()` |
| `DockModel` (per session view) | mode/expanded/revealed, asymmetric reserve (initial 208px), morph animations (120/160ms), fold machine (`COLLAPSE_DIST=96`, `EXPAND_DIST=16`, 400ms mute, 2000ms intent), adaptive layout solution cache | pure state machine helpers + GPUI animation handles |
| `SideThreadModel` (per chat) | reducer port (`use-side-thread.ts`), per-thread drafts map, stream consume, docked/floating frame (`416px` / min `160px`) | §2.8 numbers as constants |
| `GraphModel` | snapshot, positions ledger, persisted camera (`lh.graph.camera.v1`), render settings (400ms debounced save), search + folder filter, selection, detail/context state | feeds `GraphRenderer` over 6 separate channels (§2.5) |
| `GraphRenderer` (custom `Element`) | `d3-zoom` camera, `lh-core::layout` live sim, dirty-flag frame loop (0 idle CPU), hit-testing, `tiny-skia` blurred region bitmap (`REGION_EVERY=3`) | entity-backed custom `Element` |
| `ChainsModel` | source directory, query/sort (name asc default), expansion, entry/node selection (controlled or internal) | shared by chains overlay + practice picker + plugin picker |
| `SettingsModel` | canonical record mirror + write-order ticket authority (port of `components/settings/settings-dialog.tsx`) | singleton entity; dialog is a view over it |
| `DictationService` (app-global) | recorder state machine (`idle\|connecting\|recording\|stopping`; pure `lh_core::RecorderMachine` since STT2, executor struct on the root view since STT3a), destination registry, 60ms RMS meter stream | one window-wide owner; submit paths await finish for their own destination. Warm Deepgram token (3min TTL) is **server-side** in `AppDeepgramMint` (lh-server), not GPUI-owned — and currently resets per session (fresh mint per `start_deepgram_session`); intended persistence is one mint on `App` (STT3 assessment §1.5/§6.2) |
| `DemoWebViewHost` (per window) | owns docked/modal `Entity<gpui_webview::WebView>`, active demo id, sandbox IPC channel (`80..=2400` resize, error chip, Escape relay), Windows overlay-hide guard | §3.4 |
| `PluginHost` (per window) | plugin snapshot, UI store, native mount registry for core plugins, deferred webview host | contract from `05` |

**Live-turn ingestion:** `lh-server` (running on `tokio` 1.54 per `07-architecture.md`) pushes `LiveEvent::{Wire(AgentEvent), Settled, Failed, Notify(ServerEvent), Resync}` over a bounded `tokio::sync::mpsc` / `broadcast` channel bridged into GPUI's foreground executor via `cx.spawn`. Partial `message_update` snapshots coalesce per frame so only the latest partial per message id repaints. Heavy Markdown/math/Mermaid/SVG work runs on GPUI's background executor with generation-guarded publish-back so the UI thread never blocks.

```rust
pub enum SessionStatus { Ready, Submitted, Streaming, Error }
pub enum Reconciliation { Ready, Syncing, Failed }
pub struct SessionModel { /* base, tail, drafts, steer_queue, executions,
    canonical_issued/acknowledged/epoch, consume_owner: Generation, ... */ }
impl SessionModel {
    pub fn apply_wire_event(&mut self, ev: &AgentEvent) -> bool { /* did view work */ }
    pub async fn send(&mut self, input: ChatInput) -> bool { /* optimistic + ack + attach */ }
    pub async fn resume_stream(&mut self, attach_first: bool) -> Result<(), StreamError> { /* <=1 recovery */ }
}
pub trait SessionTransport: Send + Sync {
    async fn post_input(&self, input: ChatInput) -> Result<Ack, PostError>;
    fn turn_events(&self, chat_id: &str) -> BoxStream<'static, LiveEvent>;
    async fn read_record(&self, chat_id: &str) -> Result<ChatRecord, ReadError>;
}
```

### 3.3 Core rendering decisions (6 recommendations + spike gates) & media matrix

Six load-bearing rendering subsystems require firm upfront choices rather than open-ended options. Each recommendation is paired with the exact quick spike that must pass in Milestone 0 before scaling up.

#### 1. Math rendering (KaTeX / Temml parity)
- **Recommendation:** Pure-Rust **RaTeX** (`ratex-parser` + `ratex-layout` + `ratex-svg` / `ratex-render` `0.1.16`, MIT, >500k downloads) emitting cached vector/pixmap glyphs mounted via `gpui_base::text::InlineElement` (inline math) and `MarkdownPlugin` block nodes (display math), retaining raw TeX (`data-tex`) for copy-source and `RangeHighlight` indexing.
- **Why:** RaTeX is purpose-built as a pure-Rust, KaTeX-compatible math engine (zero JS, zero V8, zero WebView, deterministic offline rendering, MIT license) **and** is the exact math engine embedded inside `merman`'s `math` feature — giving LearnHarness **one unified pure-Rust math engine** across Markdown lessons, question options, answered cards, chain rows (`\land`, `\implies`), and Mermaid diagrams. *(Documented fallback if a specific KaTeX 0.18 macro gap blocks spike parity: `latex_rust` `3.0.3` MIT/Apache-2.0 — pure-Rust TeX Appendix G exact-rational layout with bundled STIX Two Math → SVG/tiny-skia PNG — or `mitex` `0.2.4` + `typst` `0.15.1` + `typst-svg` `0.15.1`.)*
- **Quick spike must prove:**
  1. Run LearnHarness's `tests/katex-security.test.ts`, `tests/render-streaming-math.test.tsx`, and `tests/repair-math-display.test.tsx` corpus through RaTeX, verifying `trust: false` (blocking `\includegraphics` / URL commands), `maxSize` bounds, `\text{...}`, `\land`/`\implies`, fractions, roots, matrices, aligned environments, and invalid-TeX literal fallback.
  2. Inline `InlineElement` baseline alignment inside `gpui-component::text::TextView` paragraphs across `proseFontSize` `12..=24` px without line-height jitter, plus horizontal scroll on wide display math and `calc(100%+0.4em)` cap inside option labels.
  3. Render latency `<2 ms` per formula with an LRU cache keyed by `(tex_hash, display_mode, font_size_tenths, fg_color, scale_factor)`.

#### 2. Mermaid fences in Markdown
- **Recommendation:** Pure-Rust **`merman` `0.12.0`** (MIT OR Apache-2.0, 425k downloads; features `all-diagrams`, `svg`, `layout-dagre`, `layout-cytoscape`, `math`, `outlined-svg`, `draw-list`), targeting Mermaid `12.4.1` with built-in RaTeX `math` labels and `Theme v2` tokens mapped from LearnHarness's active theme (dark/light mode, `fontSize: 16`, stripping `%%{init}%%`, disabling external images/links). Render via `DrawList v1` directly to GPUI paths/text (or `outlined-svg` → `resvg` pixmap cache shared by inline block and pan/zoom focus overlay).
- **Why:** Completely removes `pele` + `temml` + `<foreignObject>` webview dependencies; covers all 34 Mermaid diagram families (so sequence, class, state, ER, and mindmap diagrams emitted by agents never silently break), renders TeX labels natively via RaTeX (eliminating `resvg`'s `<foreignObject>` drop), and provides a native `DrawList v1` replay path designed for GPU UIs like GPUI. *(Leaner runner-up if `merman` compile weight is excessive on 2 cores: `mermaid-rs-renderer` `0.3.1`, MIT, 23 diagram types — lacks built-in RaTeX math labels, so `merman` is strongly preferred.)*
- **Quick spike must prove:**
  1. Incremental compile cost and binary footprint of `merman` (`all-diagrams + layout-dagre + layout-cytoscape + math + draw-list` without EPL-2.0 `layout-elk`) in `lh-ui-mermaid` isolated from backend crates.
  2. Render real LearnHarness Mermaid + `$$...$$` TeX fixtures matching `components/mermaid-render.ts` contracts (`%%{init}%%` ignored, `links: false`, `maxSize: [25, 300]`, invalid TeX → literal text, incomplete fence while streaming → spinner skeleton, error → `MermaidError` + Retry).
  3. Clean dark↔light theme re-tint without geometry jump, plus holder `em` scaling (`naturalWidth / 16`) and shared cache with the pan/zoom focus overlay.

#### 3. Plan DAG
- **Recommendation:** Native GPUI custom `Element` (`lh-ui-plan`) using **`dagre` `0.1.2`** (Apache-2.0, with `tie_keep_first` for `dagre-d3-es` byte-identical node placement), `gpui::PathBuilder` cubic B-spline (`curveBasis`) edges, baked 104-unit arrowhead geometry, GPUI's `TextSystem::shape_line` for grapheme-exact measurement (retaining `chartMeasure` stand-in for deterministic tests), and exact `components/plan-layout.ts` constants (`PAD_X=16`, `PAD_Y=9`, `NODE_W_MIN=96`, `MAX_LINE_EM=12.75`, `GAP_X=24`, `GAP_Y=48`, `GRAPH_PAD=8`, `POPUP_PAD=23`, `MARGIN_PAD=24`).
- **Why:** The reference TS app *already* renders plans without Mermaid (`plan-layout.ts` calls `dagre-d3-es` + `d3-shape` `curveBasis` directly). Native GPUI painting gives zero-latency live status updates (`visited`/`current`/`upcoming` glow moves as tagged checks stream in without re-layout), exact monochrome in-chat snapshots, right-flank marginalia (`MARGIN_MIN_W=220`, `MARGIN_GAP=16`), and 120fps popup pan/zoom (`ZOOM_MAX=4`, `FIT_PAD=16`, `FIT_ZOOM_MAX=1.5`).
- **Quick spike must prove:**
  1. Golden diff of `(x, y, width, height)` and edge waypoints from `dagre` `0.1.2` against `tests/plan-layout-node-ids.test.ts` and `tests/render-plan-block.test.tsx` (using `chartMeasure`).
  2. Crisp `curveBasis` stroke + blurred yellow current-node halo (`margin 8`, `σ=5`, reach `23px`) rendered in GPUI (either via layered alpha strokes or a cached `tiny-skia` halo sprite behind the active node box).

#### 4. Knowledge-graph canvas (`d3-force` semantics port — NOT dagre)
- **Recommendation:** Exact pure-Rust port of `src/core/layout.ts` into `lh-core::layout` implementing `d3-force` velocity-Verlet integration (`alphaDecay`, `velocityDecay`, Barnes-Hut quadtree `forceManyBody` with `theta=0.9`, `forceLink` with `1/min(degree)` stiffness and half-length `arg_` implication links, `forceX`/`forceY` gravity, `ANCHOR_RETENTION=0.85` position-space blend, O(n) cluster-centroid pull, and iterative Tarjan SCC `inferenceDepths` with `off`/`vertical`/`radial` anchoring + imp-midpoint depth), driving a custom GPUI `Element` (`GraphRenderer`) with dirty-flag scheduling (zero idle CPU), `d3-zoom` camera math (`[0.02, 40]`, `ZOOM_EASE_MS=45`), and an offscreen `tiny-skia` (`0.12.0`) blurred cluster-region bitmap (dilate at full opacity → 3-pass box blur → single alpha pass, rebuilt every `REGION_EVERY=3` live frames, blitted as a GPUI `RenderImage`).
- **Why:** Persisted `graph/positions.json` ledgers are user data; `src/core/layout.ts:7-9` explicitly replaced ForceAtlas2 because mixing engines reflows the graph on every drag, and `dagre` is strictly for the Plan DAG. Keeping one ~450-LOC pure-Rust `d3-force` engine shared between server merge-settle (`04`) and live drag physics guarantees identical equilibrium and zero surprise reflows on existing `LH_DATA_DIR` graphs.
- **Quick spike must prove:**
  1. Load `tests/fixtures/golden-data/` graph + `positions.json`: zero tick movement at rest; drag-and-release settles within tight numerical tolerance of TS `d3-force` across all `PhysicsTuning` range corners.
  2. Maintain ≥60fps on Intel UHD Graphics at 500 nodes / 1000 edges with blurred `256`–`512` region bitmap, smooth zoom-ratio label cross-fade (`LABELS_FADE_RATIO=0.5`), and 0% CPU when idle.

#### 5. Streaming Markdown with incomplete-Markdown repair
- **Recommendation:** Build `lh-ui-md` on **`gpui-component::text::TextView` / `TextViewState`** (`gpui-base::text`, backed by `markdown = "1.0.0"` mdast), fronted by a pure-Rust preprocessor + `MarkdownPlugin` suite that ports LearnHarness's exact text-recovery and security rules:
  - Streaming-only `remend`-equivalent incomplete-Markdown repair (`htmlTags: false` so `$a<b$` is never eaten; **strictly OFF in static mode** so `[3, ∞)` never repairs into a link).
  - `transformMathDelimiters` (`\(…\)`/`\[…\]` → `$…$`/`$$…$$`), `repairMathForDisplay` (`docs/tool-content-recovery.md`), `parseAlertMarker` (all 5 GitHub alert markers boxed identically as sharp-cornered fit-content outlines), and `rehypeGluePunctuation` (gluing trailing punctuation onto inline code/math via non-breaking joiners).
  - All 4 distinct security profiles (`QuestionPreview`, `PassiveMarkdown`, `CatalogReadmeMarkdown` with `COMMUNITY_README_IMAGE_COUNT=12`, `HostMarkdown`), blocking remote images by default (`[Image blocked: alt]`).
  - Leverage `TextViewState`'s built-in `push_str()` streaming, `selected_text()`, `selected_source_range()`, `rendered_text()`, `set_range_highlights(RangeHighlight)`, and `reveal_range()` — giving native GPUI equivalents for **Session Find (`::highlight`)**, **Selection → Cite/Ask**, and **`#message-<id>` 2000ms source pulse**!
  - *(Documented fallback: if `markdown-rs` / `gpui-base::text` fights `remark-breaks` newline semantics, fit-content table hugging, or inline-atomic code/math wrapping, parse with `comrak` `1.3.0` (BSD-2-Clause) into custom GPUI blocks while preserving the `RangeHighlight`/selection contracts.)*
- **Quick spike must prove:**
  1. Pass `tests/render-markdown.test.tsx`, `render-streaming-math.test.tsx`, `md-nobreak.test.tsx`, `host-markdown.test.tsx`, and `repair-math-display.test.tsx` fixtures through `lh-ui-md` + `TextView`.
  2. Confirm `RangeHighlight` + `selected_source_range` map accurately across inline RaTeX math and inline code spans for Session Find and Citation selector extraction.
  3. Confirm streaming partial code fences / math spans / tables do not trigger full-transcript re-layout (cache settled parts by `(part_id, revision)`).

#### 6. Code highlighting
- **Recommendation:** Use **`gpui-component`'s `syntect` feature (`syntect` `5.3.0` + `two-face` `0.5.3+bat-0.27.0`)** for read-only Markdown/transcript code blocks, styled with melted chrome (no header, `12px` radius, `6px` shell / `12×16px` body padding, background mix `86%` dark / `96%` light + `1px` border, line numbers ON by default unless `noLineNumbers` metastring, `startLine=N` support per `components/md-blocks.tsx:245-258`, hover copy corner with `1500ms` check feedback, and `PluginCodeBlock` override hook). Reserve `tree-sitter` strictly for the native Coding Questions core plugin editor if structural editing is required.
- **Why:** `syntect` + `two-face` uses the same TextMate grammar model as Shiki and ships **~200 languages** in a few megabytes with fast Rust compile times (crucial on a 2-core laptop), whereas enabling `gpui-component`'s 37 `tree-sitter-*` C grammars adds heavy C compilation and binary weight while covering fewer languages.
- **Quick spike must prove:**
  1. Map `HighlightTheme` from LearnHarness's active dark/light mode + `--lh-ink-code` so top 15 lesson languages (Rust, TS/JS, Python, C/C++, LaTeX, Bash, SQL, JSON, HTML, CSS, Lean/Haskell) have crisp contrast across all 11 built-in themes.
  2. Verify `startLine=N`, `noLineNumbers`, code ligatures toggle (`FontFeatures`), and background-thread highlighting on 500-line streaming code blocks without frame drops.

#### Remaining rendering needs

| Need | GPUI mechanism | Verified crates | Parity notes |
|---|---|---|---|
| SVG figures / visuals (`VisualOutputCard`) | Rasterize via `resvg` + `tiny-skia` → GPUI `img`, cached by `(content_hash, scale_bucket, inverted)` | `resvg` `0.50.0`, `tiny-skia` `0.12.0`, `image` `0.25.10` | Port `svgImageSource` display-only repairs (missing `xmlns`, `&nbsp;`→`&#160;`; downloads keep raw SVG); pixel-invert (`invert(1) hue-rotate(180deg)` equivalent) on ordinary figures only (never annotated photos). |
| Raster images / snapshots (`ImageCard`, `SubmittedImages`) | Decode via `image` → GPUI `img` (`max-h-[60vh]` natural-aspect, no enlargement) | `image` `0.25.10` | Fullscreen expand shares pan/zoom overlay with figures/Mermaid. |
| PDFs (display + figure crop) | Backend `lh-media` renders pages/crops via `pdfium-render` `0.9.6` (per `07-architecture.md`); UI renders resulting PNG snapshots only | `image` `0.25.10` in UI (`pdfium-render` in `lh-media`) | Keeps PDFium out of UI crates; learner-facing UI only displays snapshot images + `PdfBriefCard`. |
| Markdown tables & Chains tree | Markdown tables: `TextView` table styling tuned to fit-content hug (or custom `MarkdownPlugin` table block). Chains: custom rows + `chain-navigation.ts` keyboard state over `gpui-base::VirtualList` | `gpui-base::VirtualList` (`gpui-kit` `0.12.0`) | Chains is an indented collapsible tree with custom sibling nav (§2.5), not a spreadsheet grid (`DataTable`). |
| Text selection & Find highlights | `TextViewState::rendered_text()` + `set_range_highlights(RangeHighlight)` + `reveal_range()` + `selected_source_range()` | `gpui-base::text` (`gpui-kit` `0.12.0`) | Eliminates custom hit-testing for prose/code; multi-message selection across transcript rows needs a small coordinator over per-message `TextViewState` entities *(spike)*. |

### 3.4 Webview plan (`gpui-webview` 0.12.0) — interactive demos & plugin HTML

**Correction to earlier draft:** an official GPUI webview crate **does exist** — **`gpui-webview` `0.12.0`** inside `longbridge/gpui-kit` (Apache-2.0, wrapping upstream `wry` `0.57.3`, with `WebView`, `WebViewHandle`, `load_html`, `load_url`, `evaluate_script`, `set_bounds`, `set_visible`, `show`/`hide`, and `gpui-fast` native composition).

Verified platform matrix from `longbridge/gpui-kit/crates/webview/{README.md,Cargo.toml,src/lib.rs,src/linux.rs}`:

| Platform | Engine | Overlay z-order (`gpui-fast`) | Container scroll clipping |
|---|---|---|---|
| macOS (`arm64`) | `WKWebView` | **Supported** (`gpui-fast` window composition renders GPUI popovers/menus/dialogs above page) | **Does not clip** to partially scrolled GPUI containers (extends past container until hidden) |
| Windows (`x64`) | `WebView2` | **Not yet supported** (native view paints over GPUI overlays) | Partial native clip supported (`windows::NativeClip`), still risky inside dynamic scroll |
| Linux (X11 / XWayland) | `WebKitGTK` (`gtk` 0.18 + `gdkx11` 0.18) | **Supported** (`gpui-fast` composition surface) | **Does not clip** to partially scrolled GPUI containers |
| Linux (native Wayland) | **Not supported** | — | `WebView::build()` returns an error on a Wayland window (`linux.rs:68-73`) |

#### Architectural plan for LearnHarness webviews

1. **Where webviews appear (inline preview + docked/modal live pane):**
   - **Never** mount a live scrolling `WebView` directly inside the `MessageScroller` transcript (breaks scroll clipping on macOS/Linux and burns one OS browser process per historical demo card).
   - **In the scrolling transcript (`DemoOutputCard`):** render a lightweight native GPUI card showing title, status/error chip, Invert toggle (`details.ui.inverted`), Download `{slug}.html`, and either a **static thumbnail preview** (captured by the demo verifier or on first close) or a crisp "Open interactive demo" launch surface.
   - **Live interactive host (`DemoWebViewHost`):** clicking/opening a demo (or auto-opening the newest delivered demo when space allows) mounts **one reusable `Entity<gpui_webview::WebView>`** inside a **non-scrolling docked right split pane** (`gpui_component::resizable::h_resizable` / `DockArea`, sibling to the transcript — like the docked side-thread) or a **session-scoped modal `Sheet` / overlay** on narrow windows (`<928px`). The pane header carries title, demo height/fit toggle, Invert toggle, Download, Send-error-to-teacher chip, and Close (`Esc` / X).
   - *Alternative spike option (macOS/Linux only):* if the owner wants the single most recent demo *live inline* when stationary at the bottom of the transcript, keep it live only while 100% unclipped inside the viewport and swap instantaneously to its last captured raster snapshot the moment any scroll event begins (`set_visible(false)`). **Docked right split pane is the default recommendation** because it works identically on macOS, Windows, and Linux with zero scroll-clipping glitches and lets the learner read the teacher's explanation beside the interactive demo.
2. **Scroll clipping:** avoided structurally by hosting live `WebView`s exclusively in non-scrolling docked/modal containers whose `Bounds<Pixels>` never partially clip. Any resize calls `WebView::set_bounds()` (never raw Wry bounds, per `gpui-webview` docs).
3. **Z-order vs popovers, menus, dialogs, and tooltips:**
   - Enable `gpui-fast` on both `gpui-kit` and `gpui-webview` so macOS and Linux (X11/XWayland) composite GPUI overlays (`Root` dialogs, `MenuShell`, `Popover`, `Tooltip`, floating `SideThread`) cleanly **above** the webview.
   - **Windows (`WebView2`) guard:** subscribe `DemoWebViewHost` to `lh-ui-layers` — whenever any modal dialog, menu, popover, or floating side-thread overlaps the webview's `Bounds<Pixels>` on Windows (or if `gpui-fast` composition falls back at runtime), call `WebView::set_visible(false)` (displaying a static placeholder/snapshot frame underneath) and restore `set_visible(true)` when the covering layer closes.
4. **Focus & Escape ownership:**
   - `gpui-webview` already forwards native page mouse-downs to GPUI (`linux::forward_mouse_down` via `connect_button_press_event`, macOS `PageClicks`) so clicking the demo dismisses open GPUI popovers/menus and moves GPUI focus to `WebView::focus_handle()`, and releases native keyboard focus when GPUI focus moves away (`_release_keyboard`).
   - **Escape contract:** inject a capture-phase `keydown` listener in the host shell (below) that relays unhandled `Escape` presses via `window.ipc.postMessage(JSON.stringify({ type: "demo-escape" }))` to Rust, which feeds LearnHarness's snapshotted interaction-layer stack (closing the demo sheet/pane or running the abort-confirm chain — never trapping Escape inside WebKit/WebView2).
   - **Spike needed:** verify `Escape`, `Mod+K` / `Mod+B` / `Mod+,` global shortcut pass-through, and IME composition across `WKWebView`, `WebView2`, and `WebKitGTK` when focus sits inside the webview.
5. **Sandbox bridge (`components/artifacts/demo-card.tsx` parity):**
   - Never load untrusted demo HTML directly into the top-level Wry document (which has `window.ipc.postMessage`!).
   - Instead, load a minimal trusted **host shell HTML** via `load_html` containing `<iframe id="demo" sandbox="allow-scripts" srcdoc="...">` (no `allow-same-origin` → opaque origin, zero `localStorage`/cookie/origin access, **100% identical sandbox to `demo-card.tsx:216`**) and a tiny relay script in the outer shell:
     - Outer shell listens to `window.addEventListener("message", ...)` (verifying `e.source === iframe.contentWindow`), validates payloads, and forwards to `window.ipc.postMessage(...)` → Rust `wry::WebViewBuilder::with_ipc_handler(...)`.
     - **Bridge messages preserved verbatim:**
       - `{ type: "demo-resize", height }` (from injected `ResizeObserver` + `resize` + `load` + `50ms`/`400ms` timers inside `srcdoc`) → clamped **`80..=2400`** px (default **`360`** px); disables inner scrolling after first resize.
       - `{ type: "demo-error", message }` (from injected `window.onerror` / `unhandledrejection`) → displays error chip + "Fix with teacher" button calling `SessionModel` send-text.
       - `{ type: "demo-escape" }` → routes to `lh-ui-layers`.
     - **Hardening on `WebViewBuilder`:** `with_navigation_handler` blocks all top-level navigation away from the host shell (only `about:blank`/`data:`/`blob:` inside the iframe; external `http:`/`https:` links open via `open` crate if explicitly triggered, never navigating the webview); `with_new_window_req_handler` denies popups; `with_devtools(cfg!(debug_assertions))`.
     - **Invert toggle:** applies CSS `filter: invert(1) hue-rotate(180deg)` to the outer shell wrapper via `evaluate_script` and persists `details.ui.inverted` via `AppServices`.
     - **Download:** writes `{slugFilename(title)}.html` (NFKD fold, non-alnum→`-`, cap `64`, fallback `"demo"`) via `rfd` save dialog (original unmodified HTML, without bridge wrapper).
   - **Deferred community plugin HTML/JS (Milestone 4+, per `05-plugins-and-themes.md`):** host in the same `DemoWebViewHost` infrastructure (docked pane, plugin view page, or dialog) with a scoped JSON-RPC IPC shim over `window.ipc.postMessage` instead of direct host DOM access *(spike in Milestone 4 — core plugins Flashcards, Coding Questions, Drawing Pad, Rich Code Blocks port as native GPUI modules)*.
6. **Linux Wayland & Niri compositor behavior (critical for tiling Wayland compositors):**
   - Verified in `crates/webview/src/linux.rs:1-73`: GTK3/WebKitGTK **cannot** embed into a Wayland surface it does not own. `gpui-webview` explicitly requires an X11 parent window and fails `WebView::build()` with `"WebView on Linux requires an X11 window; start the application with gpui_kit::platform::linux(WindowingModes::X11)"` on a native Wayland window.
   - On **Niri** (Wayland compositor), this creates two concrete Linux launch modes:
     - **Mode A (default when embedded webviews are enabled):** launch GPUI with `gpui_kit::platform::linux(WindowingModes::X11)` so the app runs cleanly through **XWayland** (`xwayland-satellite` on Niri), giving embedded WebKitGTK + `gpui-fast` overlay composition + 16ms GTK main-loop polling inside GPUI.
     - **Mode B (native Wayland fallback / opt-in `LH_WAYLAND=1`):** launch GPUI natively on Wayland (`WindowingModes::Wayland`) for native fractional scaling, Wayland drag-and-drop, and client-side decorations, and open interactive demos in a **separate top-level GTK/Wry helper window** (owned natively by GTK on Wayland, positioned beside LearnHarness by Niri's scrolling strip!).
   - **Milestone 0 Niri Spike (mandatory):** test both Mode A (`WindowingModes::X11` under `xwayland-satellite` on Niri) and Mode B (`WindowingModes::Wayland` + top-level Wry demo window) for: (a) `gpui-fast` overlay z-order over WebKitGTK, (b) HiDPI / font sharpness and zoom ladder, (c) drag-and-drop file paths, (d) 60px titlebar drag regions + 928px sidebar-widen resize, (e) IME & Escape handoff.

### 3.5 Theming: mapping the 12 LearnHarness colors & 26 CSS custom properties onto `gpui-kit`

Verified from `docs/themes.md`, `src/core/themes.ts:23-287`, and `gpui-component/src/theme/{mod.rs,theme_color.rs,schema.rs}` (`Theme`, 141-field `ThemeColor`, `ActiveTheme`, `ThemeConfig`):

#### Architecture
- `lh-core::themes` owns the canonical 12-color `Theme` struct, 11 `BUILTIN_THEMES` presets (exact hexes from `src/core/themes.ts:144-206`), `parseThemeFile` / `themeIdFromName` (slug ≤64 chars, `-2`/`-3` collision suffixes, reserved preset ids), `effectiveColors` merge (preserving legacy override homes `appearance.background`, `mdRendering.boldColor`, `mdRendering.italicColor`, plus `appearance.colors`), `exportThemeFile`, and `shiftHex(surface, mode == Dark ? +14 : -14)`.
- On startup (before opening the first window — zero wrong-theme first frame) and on every appearance change, `lh-ui-theme::sync_theme(effective, mode, typography, cx)` writes:
  1. **`gpui_component::Theme::global_mut(cx)`** (so every `gpui-component` widget automatically inherits LearnHarness's palette via `cx.theme()`), **and**
  2. **`LhThemeExt` (GPUI `Global`)** carrying the 5 LearnHarness-specific semantic tokens that have no 1:1 `ThemeColor` slot (`lh_accent`, `lh_line_strong`, `lh_ink_strong`, `lh_ink_italic`, `lh_ink_code`), plus typography tokens (`prose_size`, `prose_leading=1.5`, `input_leading=1.25`, `heading_weight`, `code_ligatures`, `serif_titles`, `transcript_max_rem`), code-well mix color (`mix(background, black, 86% dark / 96% light)`), and window-chrome contrast ink (`#e5e5e5` vs `#1a1a1a` by WCAG luminance from `electron/appearance-chrome.cjs:65-79`).

#### Exact mapping: 12 LearnHarness colors → 26 CSS custom properties → `gpui_component::ThemeColor` & `LhThemeExt`

| # | LearnHarness 12-color key | CSS custom property (`src/core/themes.ts:259-286`) | `gpui_component::ThemeColor` target field(s) | `LhThemeExt` / notes |
|---|---|---|---|---|
| 1 | `background` | `--background` | `background`, `title_bar`, `status_bar`, `sidebar`, `list`, `table`, `accordion`, `tab_bar` | Also drives native window background (`WindowOptions`). |
| 2 | `text` | `--foreground` | `foreground`, `sidebar_foreground`, `table_head_foreground`, `table_foot_foreground`, `tab_active_foreground`, `description_list_label_foreground` | Base ink everywhere. |
| 3 | `surface` | `--card` | `group_box`, `tab`, `tab_bar_segmented`, `table_head`, `table_foot`, `description_list_label` | Cards, dock shell, composer blob, graph chrome (`bg-card/85`). |
| 4 | `text` | `--card-foreground` | `group_box_foreground`, `button_foreground` | Text on card surfaces. |
| 5 | `surface` | `--popover` | `popover` | `Popover`, `Tooltip`, `MenuShell`, `Select`/`Combobox` panels. |
| 6 | `text` | `--popover-foreground` | `popover_foreground` | Text inside popovers/menus/tooltips. |
| 7 | `text` | `--primary` | `primary`, `button_primary`, `sidebar_primary`, `progress_bar`, `slider_bar`, `slider_thumb`, `caret`, `link` | Note: in LearnHarness, `--primary` is **`text`** (high-contrast monochrome primary buttons, graph nodes, Find active highlight), NOT `accent`! |
| 8 | `background` | `--primary-foreground` | `primary_foreground`, `button_primary_foreground`, `sidebar_primary_foreground` | Inverted text on primary buttons. |
| 9 | `surface` | `--secondary` | `secondary`, `button`, `button_secondary`, `list_head` | Secondary controls and subtle buttons. |
| 10 | `text` | `--secondary-foreground` | `secondary_foreground`, `button_secondary_foreground` | Text on secondary controls. |
| 11 | `surface` | `--muted` | `muted`, `skeleton`, `list_even`, `table_even`, `scrollbar` | Muted panels, skeletons, chips (`bg-muted/30`..`/50`). |
| 12 | `textMuted` | `--muted-foreground` | `muted_foreground`, `tab_foreground`, `scrollbar_thumb` | Secondary text, hints, graph edges/labels, inactive tabs. |
| 13 | `shiftHex(surface, ±14)` | `--accent` *(hover surface)* | `accent`, `list_hover`, `list_active`, `table_hover`, `table_active`, `button_hover`, `button_secondary_hover`, `sidebar_accent`, `tab_active`, `secondary_hover` | **Critical distinction:** `--accent` in shadcn & `gpui-component` is the **hover/selection surface** (`surface +14` dark / `-14` light), NEVER the highlight color! |
| 14 | `text` | `--accent-foreground` | `accent_foreground`, `sidebar_accent_foreground`, `list_highlight_foreground` | Text on hovered/active rows. |
| 15 | `error` | `--destructive` | `danger`, `button_danger`, `red` (+ derived `danger_hover`/`danger_active` & `danger_foreground` by WCAG contrast) | Destructive buttons & alerts (`border-destructive/50`, `bg-destructive/10`). |
| 16 | `border` | `--border` | `border`, `sidebar_border`, `title_bar_border`, `status_bar_border`, `table_row_border`, `window_border`, `list_active_border`, `table_active_border` | All 1px hairlines and card/dialog borders. |
| 17 | `border` | `--input` | `input` | Input/textarea/number-input outlines. |
| 18 | `accent` | `--ring` | `ring`, `drag_border`, `drop_target`, `switch` (checked), `selection` (at 25% alpha) | Focus/drag indicators and active toggles. |
| 19 | `accent` | `--lh-accent` | *(mirrored into `ring`, `switch`, `drag_border`)* | **`LhThemeExt.lh_accent`**: selected theme card ring (`2px card + 1px lh_accent`), toggle checked track, accent badges. |
| 20 | `text` | `--lh-line-strong` | *(no direct `ThemeColor` slot)* | **`LhThemeExt.lh_line_strong`**: Plan DAG box strokes, key-idea callout crisp outline. |
| 21 | `bold` | `--lh-ink-strong` | *(no direct `ThemeColor` slot)* | **`LhThemeExt.lh_ink_strong`**: Markdown `**strong**` ink (weight 700). |
| 22 | `italic` | `--lh-ink-italic` | *(no direct `ThemeColor` slot)* | **`LhThemeExt.lh_ink_italic`**: Markdown `*em*` ink. |
| 23 | `code` | `--lh-ink-code` | *(no direct `ThemeColor` slot)* | **`LhThemeExt.lh_ink_code`**: inline `code` ink + base token for `HighlightTheme`. |
| 24 | `error` | `--lh-error` | `danger`, `red` | Wrong quiz marks, failed badges, Surrendered outcome. |
| 25 | `success` | `--lh-success` | `success`, `button_success`, `green` | Correct quiz marks, Solved outcome, Next problem button, connected state. |
| 26 | `warning` | `--lh-warning` | `warning`, `button_warning`, `yellow` | Warnings, Solved-with-hints outcome, partial states. |

**Mandatory `gpui_component::Theme` scalar & policy overrides (set in `sync_theme`):**
- `theme.mode = if lh.mode == Dark { ThemeMode::Dark } else { ThemeMode::Light }`.
- `theme.focus_ring = false` — enforces LearnHarness's global `*:focus/:focus-visible { outline: none }` no-ring law cleanly across all `gpui-component` controls (keyboard walk highlights in docks/trees paint explicitly).
- `theme.radius = px(8.0)`, `theme.radius_lg = px(12.0)` (matching `--radius-md: 8px`, `--radius-lg: 12px`; cards/docks use explicit `px(16.0)` for `--radius-xl`).
- `theme.font_family` = resolved reading font (default `"Source Sans 3"`; installed copy wins over bundled) and `theme.mono_font_family = "JetBrains Mono"` (UI chrome uses `mono_font_family`, prose uses `font_family`, titles use `"lh-cmu"` when `serif_titles` is on else `font_family` weight 900).
- `theme.font_size = px(prose_font_size as f32)` (12–24, default 16); UI chrome uses LearnHarness's exact ladder (`11 / 12.5 / 14 / 16 / 20 / 25 / 32` px) rather than Kit's default scale.
- `theme.scrollbar_mode = ScrollbarMode::Scrolling` (transient overlay scrollbars; tune linger/fade to 900ms/300ms to match `OverlayScrollArea`, §2.10).
- `theme.colors.overlay` = `background` at 80% alpha (`bg-background/80` backdrop for Settings/Setup/overlays).
- `theme.highlight_theme` = rebuilt `HighlightTheme` matching `mode` and `lh_ink_code` for `gpui-component/syntect`.
- **Fonts & reduced motion:** bundle `JetBrains Mono`, `Source Sans 3`, and `CMU Serif` (`public/fonts/cmunbx.ttf`) into the binary and register at boot via GPUI's `TextSystem::add_fonts`. Enumerate installed system families per platform (`font-kit` / CoreText / DirectWrite / Fontconfig) for the Settings → Appearance Reading font picker, keeping the curated 12-family fallback list and honest footer strings (§2.6). Reduced motion reads `gpui-base`'s built-in OS detector (`ashpd` on Linux, `NSWorkspace` on macOS, `SystemParametersInfoW` on Windows).

### 3.6 Keyboard / action system mapping

GPUI Actions (typed structs via `actions!`) dispatched via keymap context bindings — one `LhAction` enum mirroring `src/core/keyboard.ts` `KeyAction` + plugin actions:

| Core action id | GPUI Action | Default binding (context) |
|---|---|---|
| `toggle-dictation` | `ToggleDictation` | `mod+d` (global) |
| `open-settings` | `OpenSettings` | `mod+,` |
| `open-model-picker` | `OpenModelPicker` | `mod+k` |
| `cycle-thinking` | `CycleThinking` | `shift+tab` — intercepted in global keydown filter before GPUI/Kit focus traversal |
| `toggle-sidebar` | `ToggleSidebar` | `mod+b` |
| `sessions-search` | `FocusSessionSearch` | `mod+shift+f` |
| `jump-graph` | `GoHome` | `mod+g` |
| `new-session` | `NewSession` | `mod+n` |
| `rename-session` | `RenameSession` | `f2` (chat context) |
| `toggle-user-thinking` / `-why` / `-agent-thinking` | `ToggleDisclosure(kind)` | `mod+t` / `mod+y` / unbound |
| `toggle-question-thread` | `ToggleQuestionThread` | `mod+j` (chat + active question context) |
| `find` | `Find` | `mod+f` (surface context: session / graph / chains — topmost eligible surface wins) |
| `cheat-sheet` | `ToggleCheatSheet` | `?` (non-typing contexts only) |
| *(display-only)* | — (no Action; rendered in cheat sheet & Keyboard settings with binding text) | `tab` / `↑` / `↓` / `space` / `enter` per dock |
| `field-cycle` | `CycleFields` | `tab` (custom handler; native GPUI Tab focus traversal disabled globally via `window.intercept_keystrokes`) |
| *(internal)* | `CancelDictation`, `AbortTurnAsk` | Esc fallback chain (not rebindable). *(Not built yet — see status note below.)* |

Rules enforced in the single window keydown interceptor (`cx.intercept_keystrokes`, in order): IME composing guard → plugin-question suppression → Esc snapshot owner (`lh-ui-layers`, one physical Esc = at most one action) → Tab / Shift+Tab special-cases (disabling native focus traversal everywhere except private connection-dialog traps) → `eventBinding` normalization (incl. non-ASCII physical `KeyA–Z` / `Comma` fallback; `mod` accepts both `⌘` and `Ctrl` on macOS) → typing-surface guard (only `mod`/`alt` combos fire while an `Input`/`Textarea` is focused) → focused-plugin shortcut claim → surface-eligible action dispatch. Rebinding captures the next non-modifier keydown in Settings → Keyboard, persists overrides to a device-local JSON file (never `settings.json`, per `01`), and updates the single registry driving both Settings and the `?` cheat sheet. **Status (STT3a correction, assessment §6.6):** this interceptor infrastructure does not exist in `lh-app` yet (zero key-handling code at STT3a); STT3c lands the scoped minimum (root-div `on_key_down` for Mod+D toggle + Esc-cancels-dictation-only), and the full interceptor above remains future work.

### 3.7 Window chrome, zoom, menus, files, dictation (platform layer)

- **Window & chrome:** single main window (`1440×900`, min `640×600`, title `"LearnHarness"`, pre-filled effective theme background before show). Custom 60px top-bar bands built on GPUI `TitlebarOptions` + `WindowControlArea::Drag` (and `WindowControlArea::Close`/`Minimize`/`Maximize` on Win/Linux; `gpui_component::TitleBar` patterns verified in `crates/component/src/title_bar.rs`). macOS traffic lights positioned at `{x: 16, y: 22.5}` via `TitlebarOptions::traffic_light_position`; sidebar auto-close below `928px` + programmatic window widen to `928px` on reopen while narrow (top-left anchored).
- **Zoom:** owned scale ladder `[0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0]` via `Mod+=`/`+`/`-`/`0` (single dispatch path, clamped `[0.75, 2.0]`), applied as GPUI `rem_size` / layout scale (`window.set_rem_size(px(16.0 * zoom))` + explicit pixel-constant gutters `92px / zoom` for macOS traffic lights, matching Electron's contract).
- **Menus & external links:** native macOS menu bar (`AppMenuBar` / `gpui::Menu` via `gpui-component::native_menu`: About, Check for Updates…, Hide, Quit, Edit Undo/Redo/Cut/Copy/Paste/SelectAll, View Zoom/Fullscreen, Window). In-app dropdown/context menus use our `MenuShell` placement geometry over `Popover`/`PopupMenu` (§3.8). External links open via `open` (`5.4.5`), strictly allowlisting `http:`, `https:`, `mailto:` (drop & log all other schemes).
- **File pickers, drag-drop & clipboard:** `rfd` (`0.18.0`) for multi-file and single-folder pickers (`AttachmentPopup` Files…/Folder… + Notes Import Files…/Folder…); `open` for "Open plugins folder". Drag-and-drop uses GPUI's `ExternalPaths` drop event scoped strictly to the content area (sidebar drops rejected/no-op), detecting directories via `std::fs::metadata(p).is_dir()` (never recursing), applying `quoteFilePath` rooted-path validation and skipped-count notices. Clipboard uses GPUI's native `cx.write_to_clipboard` / `cx.read_from_clipboard` (no extra `arboard` dependency needed unless custom clipboard formats arise).
- **Dictation (`DictationService`):** `cpal` (`0.18.2`, `lh-app` only) mic capture + hand-rolled linear resampler to 16kHz mono PCM linear16 (no `rubato` — PORT-PLAN delegated default "linear resample first, no AEC — recorded risk") → in-process backend hosted in `lh-server` (`crates/lh-server/src/stt.rs`): batch engines (`openai`/`groq`/`custom`/`parakeet`) via `App::transcribe_batch`, Deepgram streaming via the server-hosted driver fed PCM frames through `DeepgramSessionHandle` (`nova-3`, `interim_results=false`, `endpointing=300`; socket, token mint and warm cache are server-side). **Superseded:** the earlier direct GPUI→Deepgram `tokio-tungstenite` WebSocket design (and its `0.30.0` pin; workspace pin is `0.28`) — the GPUI executor never opens the socket (STT3 assessment §6.1). STT3a shipped batch-first: Deepgram-engine recording is refused pre-mic until the streaming wiring (STT3b). Preserves 100% of §2.10 contracts: deferred finals flushed once at teardown, `finishDictation()` before submit, 256-frame pre-OPEN queue, 3min warm token TTL, 1 reconnect on abnormal close, 3000ms stop safety net, 60ms RMS ring (`48` cells, `-50..-10` dB), explicit destination registry (`side:<id>` never hijacks main). **Do not use `gpui-component/speech`** (it wraps OS speech recognizers — incompatible with Deepgram Nova-3 + deferred-final + language catalog parity).
- **Updates:** `cargo-packager-updater` (per `07-architecture.md`) behind a thin `UpdateService` implementing §2.11's exact state machine (`idle|checking|downloading|up-to-date|downloaded|error|disabled`, startup + 24h checks, `general.autoUpdate === false` opt-out, silent download, install-on-quit, banner dismiss per-window).

### 3.8 Complete `gpui-kit` 0.12.0 component mapping (every LearnHarness UI group)

Every LearnHarness component group from §2 mapped to verified `gpui-kit` `0.12.0` (`gpui-component` / `gpui-base` / `gpui-webview`) primitives or `"custom element"` with reason:

| LearnHarness component group (§2) | Concrete `gpui-kit` 0.12.0 component(s) | Strategy & reason |
|---|---|---|
| **App shell, overlay host & backdrops** (§2.0, §2.9, §2.11) | `gpui_base::Root`, `gpui_base::FocusTrapElement`, `gpui_component::TitleBar` (`WindowControlArea`) | Use `Root` as the single top-level window host and `WindowControlArea::Drag` for 60px titlebar bands; layer `lh-ui-layers` on top for snapshotted Esc ownership, opening leases, and `CloseOutcome` (`closed\|blocked\|handled\|pending`). |
| **Sidebar & folder tree** (§2.4) | `gpui_component::scroll::Scrollbar` (`ScrollableElement`), `gpui_component::input::Input` (search + inline rename), `gpui_component::menu::ContextMenu` + **custom element** for folder tree & slide | Kit `Sidebar` is fixed-chrome navigation; LearnHarness's 288px inline sidebar, `<928px` auto-close/widen, 18px/depth guide rails, kind-filter segmented control, fuzzy search walk, and drag-org payload need custom rows over `VirtualList` + `Input`. |
| **Activity dock** (§2.4) | `gpui_component::collapsible::Collapsible`, `gpui_component::scroll::Scrollbar`, `gpui_component::button::Button` | Pin above Settings row; each running job/extraction row expands inline detail via `Collapsible` with `max-h-[40dvh]` scroll and always-visible End button. |
| **Home (Graph mode & MinimalHome) & New-session draft** (§2.1, §2.2) | `gpui_component::popover::Popover` (cost panel, render settings, folder filter), `gpui_component::button::Button`, `gpui_component::button::ButtonGroup` (`Teach \| Practice` segmented), `gpui_component::input::Input` (node search), + **custom element** (`GraphRenderer`) | Floating chrome cards (`bg-card/85`) compose from Kit primitives; `GraphView` canvas is a custom GPUI `Element` (§3.3 #4). |
| **Transcript scroller & message rows** (§2.3) | `gpui_component::message_scroller::MessageScroller` (`MessageScrollerState`), `gpui_component::separator::Separator`, `gpui_component::collapsible::Collapsible` (`Reasoning`, `ThinkingBlock`, `GraphContextCard`, `ProbeDoneCard`, `ToolCallCard`) | `MessageScroller` provides virtualized tail-following (`FollowMode`, `is_following_tail()`, `scroll_to_item()`, `remeasure_items()`, jump-to-bottom button); user document-style rail rows and `PhaseDivider` are lightweight `div` compositions. |
| **Streaming Markdown, code blocks, callouts, tables** (§2.10) | `gpui_component::text::TextView` (`TextViewState`, `MarkdownPlugin`, `InlineElement`, `RangeHighlight`), `gpui_component::highlighter` (`syntect` + `two-face`) | `TextView` provides incremental `push_str`, multi-block selection, `selected_source_range()`, `RangeHighlight` + `reveal_range()`, and `MarkdownPlugin` hooks for RaTeX math, `merman` diagrams, melted code blocks, and sharp-cornered key-idea callouts (§3.3 #5–6). |
| **Math (inline & display) & Mermaid fences** (§2.10) | **Custom element** via `gpui_base::text::InlineElement` + `MarkdownPlugin` (backed by `ratex-*` and `merman`) | GPUI Kit has no native math or Mermaid renderer; custom plugins plug directly into `TextView` (§3.3 #1–2). |
| **Plan DAG (in-chat, popup, right-flank marginalia)** (§2.10) | **Custom element** (`lh-ui-plan` over `dagre` 0.1.2 + `gpui::PathBuilder`) inside a session-scoped view layer | Custom `curveBasis` layout, live status glow, and fit-floor pan/zoom (`ZOOM_MAX=4`, `FIT_ZOOM_MAX=1.5`) (§3.3 #3). |
| **Knowledge graph canvas** (§2.5) | **Custom element** (`GraphRenderer` over `lh-core::layout` `d3-force` + `tiny-skia` blurred region bitmap) | Canvas 2D equivalent: dirty-flag rAF loop, `d3-zoom` camera, picking, region hulls/labels (§3.3 #4). |
| **Graph render settings panel** (§2.5) | `gpui_component::popover::Popover`, `gpui_component::slider::Slider` (`SliderState`), `gpui_component::checkbox::Checkbox`, `gpui_component::select::Select` (`SelectState`) | 11-stop ladder sliders (0–100 step 10) and log physics sliders (0–100 step 5) map directly onto Kit `Slider` + `Checkbox` + `Select` inside a `w-72 max-h-[60vh]` `Popover`. |
| **Chains browser & practice/plugin node pickers** (§2.5) | `gpui_base::VirtualList` (`VirtualListScrollHandle`), `gpui_component::checkbox::Checkbox`, `gpui_component::input::Input` (search + inline rename), `gpui_component::tag::Tag` (proposition chips) + **custom nav** | Kit `Tree` and `DataTable` do not match LearnHarness's 36px/depth bracketed tree + sortable Name/Props/Created columns + sibling-only ↑/↓/←/→ keyboard nav; compose custom rows over `VirtualList` with RaTeX `\land`/`\implies` inline glyphs. |
| **Composer, `PathInput` (chips), thinking & answer fields** (§2.10) | `gpui_component::input::Input`, `gpui_component::input::Textarea`, `gpui_component::input::InputState`, `TextareaState`, `InlineToken`, `InlineTokenSpan`, `InputContent`, `InputToken` | **Major Kit win:** `gpui-component` 0.12 natively implements atomic byte-range inline tokens (`InlineToken` + `InputToken` + `InputContent`) inside its Rope-backed `Input`/`Textarea` with undo/IME/caret/selection! Wrap in `lh-ui-input` for file-path/citation serialization, `spaceBefore/After` rules, and Enter/Shift+Enter/Esc hooks. |
| **Session dock overlay (`DockOverlay`), question & practice docks** (§2.3, §2.10) | `gpui_component::button::Button`, `gpui_component::input::Textarea` (thinking/answer), `gpui_component::input::Input` (`Other…`), `gpui_component::badge::Badge` + **custom elements** for `DockOverlay` fold/morph machine, `ConfidenceRail`, & adaptive 2-column solver | Kit `DockArea` is an IDE tab-panel workspace, not a morphing bottom composer/question shell. Keep `DockOverlay`'s 120ms/160ms morph, `COLLAPSE_DIST=96`/`EXPAND_DIST=16` fold machine, 6-stop color `ConfidenceRail` (`0/30/50/70/90/100`), and 16px-grid adaptive column solver as dedicated custom elements. |
| **Dictation bar & live RMS meter** (§2.10) | `gpui_component::button::Button` + **custom element** for 48-cell 60ms RMS bar strip (`cpal` + `tokio-tungstenite`) | Reject `gpui-component/speech` (OS recognizer, wrong semantics); paint the 48-cell 2px-bar/2px-gap meter directly in a lightweight custom element (16Hz redraw isolated from page). |
| **StatsBar, model/thinking/cache/provider/font/language/search menus** (§2.3, §2.6, §2.9) | `gpui_component::popover::Popover`, `gpui_component::searchable_list::SearchableList` (`SearchableListState`), `gpui_component::combobox::Combobox`, `gpui_component::menu::PopupMenu` + **custom placement wrapper** (`MenuShell`) | Use `SearchableList` / `PopupMenu` internals wrapped in our `MenuShell` placement geometry (gap 4, edge 8, flip-only-when-crushed, clamped walk on search menus, wrap-walk on non-search menus, Settings scroll lock). |
| **Side-thread companion (docked & floating)** (§2.8) | `gpui_component::resizable::ResizablePanelGroup` (docked 352px sibling) + `gpui_component::text::TextView` (replies) + `gpui_component::input::Textarea` (`maxLength 8000`) + **custom floating 8-handle frame** (`416px` / min `160px`, `50%` opacity + blur, macOS traffic-light clearance) | Kit `Sheet` is edge-only; floating 4-edge/4-corner drag+resize with persisted dimensions and 3-bar side mic meter needs a small custom overlay view (`lh-ui-side`). |
| **Interactive HTML demos & deferred plugin HTML** (§2.10, §3.4) | `gpui_webview::WebView`, `gpui_component::resizable::h_resizable` / `gpui_component::dock::DockArea` / `gpui_component::sheet::Sheet` | Live `WebView` hosted in docked right split pane or modal sheet; inline transcript card is a native GPUI preview/control card (§3.4). |
| **Artifacts (Dispatch, Research/PDF Brief, Visual, Image, ToolCall, ProbeDone)** (§2.10) | `gpui_component::collapsible::Collapsible`, `gpui_component::badge::Badge`, `gpui_component::switch::Switch` (Invert), `gpui_component::alert::Alert` (failures), `gpui_component::shimmer::ShimmerText`, `gpui_component::text::TextView`, + **custom element** for `BrailleSpinner` (exact 10-frame 80ms bitmaps) | Kit `Spinner` is a circular arc, not LearnHarness's 10-frame braille bitmap (`4×8` dots); keep `BrailleSpinner` as a tiny custom element. |
| **Settings dialog (all tabs), Setup dialog, Confirm/Delete/Prompt/Connection/Catalog/Cheat-sheet dialogs** (§2.6, §2.7, §2.9) | `gpui_component::dialog::Dialog` / `AlertDialog` (framing via `Root`), `gpui_component::input::Input`, `NumberInput`, `Textarea`, `gpui_component::switch::Switch`, `Checkbox`, `Select`, `Slider`, `Button`, `Alert`, `Separator`, `Kbd`, `gpui_component::text::TextView` | Use Kit form controls (`Switch`, `Checkbox`, `Select`, `Slider`, `NumberInput`, `Input`, `Kbd` for Keyboard tab & `?` cheat sheet) inside our exact dialog sizes (`920×620`, `640px`, `1280×768`, `max-w-sm/lg/xl/4xl`), `settings-dialog-pop` 150ms scale/fade, and `SettingsModel` ticketed-write authority. (Do not adopt Kit's `setting` page layout wholesale — LearnHarness's row/group geometry and `MenuShell` scroll lock are bespoke.) |
| **Session Find, Selection Toolbar & Citation Popovers** (§2.10) | `gpui_component::input::Input` (Find bar), `gpui_component::text::RangeHighlight`, `gpui_component::popover::Popover`, `gpui_component::hover_card::HoverCard`, `gpui_component::input::Textarea` (8000-char comment editor), `gpui_component::tag::Tag` (citation chip) | `RangeHighlight` + `reveal_range` directly power Find and citation reveal; Selection Toolbar is a small floating `Popover`-like bar with pointerdown-non-focusing buttons so text selection survives clicks. |
| **Tooltips, Hints, Update banner & Notices** (§2.9, §2.10, §2.11) | `gpui_component::tooltip::Tooltip` + `gpui_base::TooltipDefaults` (already defaults to **500ms delay / 300ms grace**!), `gpui_component::kbd::Kbd`, `gpui_component::notification::Notification` (optional for update banner/toasts), `gpui_component::alert::Alert` | `TooltipDefaults` matches `TOOLTIP_DELAY_MS=500` / warm skip `300ms` out of the box (set `.with_move_transition(false)` if instant swap is preferred); passive tooltips never join `lh-ui-layers`. |
| **Core plugins (Flashcards, Coding Questions, Drawing Pad, Rich Code Blocks)** (§2.10, `05`) | Native GPUI modules over `gpui-component` (`Input`/`EditorState` + `tree-sitter` for Coding Questions, custom `canvas` `Element` for Drawing Pad, `TextView`/`Dialog`/`Sheet` for Flashcards, `syntect` for Rich Code Blocks) | Matches `07-architecture.md` & Priority #4: core plugins ship natively in Rust/GPUI; community API v1 plugins defer to Milestone 4+. |

---

## 4. Risks and hard parts

1. **GPUI pre-1.0 churn & `gpui-kit` pin cadence.** `gpui-kit` `0.12.0` pins
   exact `gpui-pre =0.3.15` (or `gpui-fast 0.1.20`) snapshots; upstream GPUI
   breaking changes flow through Longbridge's release cadence. Budget Milestone 0
   spikes on macOS, Windows, and Linux (Niri) before scaling feature work.
2. **Linux Wayland / Niri + `gpui-webview` & Windows `WebView2` airspace.**
   `gpui-webview` `0.12.0` requires X11/XWayland on Linux (`WindowingModes::X11`
   — native Wayland returns an error in `linux.rs`), and Windows `WebView2` does
   not yet support `gpui-fast` overlay composition (requires hiding the webview
   whenever a GPUI modal/menu overlaps it). Hosting live interactive demos in a
   non-scrolling docked right pane / modal sheet eliminates scroll-clipping bugs,
   but the Niri XWayland vs native-Wayland+detached-window spike is a hard
   Milestone 0 gate (§3.4).
3. **Math rendering fidelity & baseline alignment (RaTeX in `TextView`).**
   RaTeX (`0.1.16`) is pure-Rust KaTeX-compatible and shares its engine with
   `merman`'s `math` feature, drastically reducing risk vs building custom MathML
   layout — but subtle KaTeX 0.18 macro differences, `trust: false` enforcement,
   and `InlineElement` baseline alignment inside `TextView` paragraphs across
   `12–24px` prose sizes must pass the Milestone 0 math corpus spike (§3.3 #1).
4. **Mermaid compile weight & `pele` parity (`merman` 0.12.0).** `merman`
   solves full Mermaid 12.4.1 + RaTeX math rendering natively with zero webview,
   but pulling all 34 diagram families + `math` adds compile weight (isolate in
   `lh-ui-mermaid` outside `--exclude lh-app` backend runs). Theme v2 token
   parity and `%%{init}%%` stripping must be verified on real lesson fixtures.
5. **`PathInput` chip editing edge cases.** `gpui-component` `0.12.0`'s
   `InlineToken` / `InputContent` / `InputToken` gives atomic byte-range tokens
   over Rope out of the box, removing the need to build a rope editor from
   scratch — but LearnHarness's `spaceBefore`/`spaceAfter` citation insertion,
   caret save/restore across blur (for Cite button clicks), paste/drop path
   insertion, and IME composition around tokens still need thorough integration
   tests.
6. **Multi-message transcript text selection.** `TextViewState` provides
   single-message `selected_source_range()` and `RangeHighlight` (`::highlight`
   and `#message-<id>` reveal), eliminating custom single-block hit-testing,
   but cross-message selection drag across heterogeneous transcript rows still
   needs a lightweight coordinator over per-message `TextViewState` entities.
7. **Streaming markdown stability & `remend` parity.** Re-deriving LearnHarness's
   `remend` (`htmlTags: false`), `transformMathDelimiters`, `repairMathForDisplay`,
   `rehypeGluePunctuation`, and 4 security profiles in Rust (`lh-ui-md`) on top
   of `TextView` (`markdown = 1.0.0`) must be corpus-tested against the TS
   fixtures so static `[3, ∞)` never breaks and streaming never thrashes layout.
8. **Dock height/fold machine.** The current machine exists because of a dozen
   oscillation bugs (geometry mutes, intent suppression, reserve asymmetry).
   Port the *tests* first (§6), then the machine; a simplified dock will
   regress visibly within days of real use.
9. **Graph physics/render parity (`d3-force`, not dagre).** Porting
   `src/core/layout.ts` (Barnes-Hut `forceManyBody`, `forceLink` with half-length
   `arg_` links, `ANCHOR_RETENTION=0.85`, cluster pull, Tarjan SCC depth anchor)
   + `tiny-skia` 3-pass blurred region bitmap + label cross-fade must match
   settled positions saved in user ledgers (`graph/positions.json`) without
   reshuffling existing graphs on load or drag.
10. **Keyboard/focus law.** "No native Tab traversal + snapshotted Esc +
    terminating layers" fights both GPUI defaults and Kit component defaults
    (and requires `theme.focus_ring = false`). Every menu/dialog/input needs the
    `lh-ui-layers` eligibility check; missed spots = covered fields receiving
    actions.
11. **Plugin UI surface area (deferred community API v1).** Porting the 4 core
    plugins (Flashcards, Coding Questions, Drawing Pad, Rich Code Blocks) as
    native GPUI modules keeps v1 clean, while arbitrary community API v1 DOM
    plugins require either a `gpui-webview` IPC shim or a Plugin API v2 in a
    later milestone (`05-plugins-and-themes.md`).
12. **Native font enumeration + arbitrary reading fonts.** `queryLocalFonts`
    has no single GPUI API; per-OS enumeration (`font-kit` / Fontconfig /
    CoreText / DirectWrite) must preserve installed-over-bundled precedence and
    the curated 12-family fallback with honest footer copy.
13. **Dictation capture.** Browser `AudioWorklet` + `getUserMedia` replaced by
    `cpal` loses browser AEC/noise-suppression DSP (Deepgram-side handling may
    differ audibly); OS mic permission prompts and resampling to 16kHz mono
    require platform testing *(verify on target hardware)*.
14. **Performance of long transcripts.** Virtualizing multi-thousand-part
    transcripts via `MessageScroller` with cached settled-part `TextViewState` /
    RaTeX / `merman` / `resvg` outputs is mandatory so streaming tail updates
    never re-layout history.

---

## 5. Open questions for the owner

*(Note: Frontend `GPUI + gpui-kit 0.12.0 + gpui-webview 0.12.0`, in-process
`lh-server` + optional `axum`, Node Pi sidecar, and `d3-force` graph physics
are already decided. Remaining open UI questions:)*

1. **Interactive demo placement (docked right split pane vs inline stationary
   live-swap):** Approve hosting live `gpui-webview` demos in a **docked right
   split pane** (or modal sheet on narrow windows `<928px`) with a preview/launch
   card in the scrolling transcript (§3.4), or do you want a spike on stationary
   inline live-swap on macOS/Linux (which still falls back to snapshot while
   scrolling)?
2. **Linux / Niri launch mode:** Because `gpui-webview` requires X11/XWayland
   (`WindowingModes::X11`), should Linux default to **XWayland (`WindowingModes::X11`)**
   for embedded demos (with `gpui-fast` overlays), or run **native Wayland** and
   open interactive demos in a separate top-level GTK/Wry window on Niri?
   *(To be decided after the Milestone 0 Niri spike.)*
3. **Math tolerance (RaTeX vs KaTeX 0.18.2):** Approve RaTeX (`0.1.16`) as the
   unified pure-Rust math engine for Markdown + Mermaid, and confirm whether
   minor glyph/metric differences from KaTeX 0.18.2 DOM output are acceptable
   provided all formulas in the corpus render cleanly and accurately.
4. **`gpui-fast` vs `gpui-pre` default:** Approve enabling `gpui-fast`
   (`0.1.20`) on `gpui-kit` + `gpui-webview` for macOS/Linux overlay composition
   above webviews (falling back to `gpui-pre` + hide-under-overlay only if the
   Milestone 0 spike finds regressions)?
5. **Core vs community plugins at v1:** Confirm porting the 4 core plugins
   (Flashcards, Coding Questions, Drawing Pad, Rich Code Blocks) as native
   GPUI modules in v1 and deferring arbitrary community API v1 DOM plugins to a
   later milestone (`gpui-webview` IPC bridge or Plugin API v2, per `05`).
6. **Dictation on desktop:** **Decided 09 Dec 2026 (PORT-PLAN delegated
   default):** keep Deepgram cloud semantics with `cpal` (`0.18.2`) capture
   and a linear resampler first, accepting the loss of browser
   echo-cancellation DSP (no AEC — recorded risk; a small Rust AEC/NS crate
   may come later) rather than switching to Kit's OS speech recognizer
   (`gpui-component/speech`, rejected). STT3a landed the cpal capture core.
7. **Browser / LAN mode:** GPUI is desktop-only, while `07-architecture.md`
   keeps an optional `axum` headless server (`lh-http`). Confirm whether
   dropping the interactive browser UI is acceptable for v1 (desktop GPUI only),
   or if a web UI / GPUI-WASM surface is needed later.
8. **Reading-font enumeration:** Acceptable to ship curated-list fallback when
   platform font enumeration fails (preserving today's honest footer), or is
   full installed-font enumeration across macOS/Windows/Linux a v1 launch gate?
9. **Zoom:** Confirm keeping the owned zoom ladder `[0.75..=2.0]` via GPUI
   `rem_size` + physical-constant traffic-light gutters (`92px / zoom`).

---

## 6. Parity tests

Existing suites that pin UI behavior (all under `learnharness/tests/`; run
against the TS app today, port the *cases* to Rust black-box tests per 08).
Grouped by surface; `render-*` suites are SSR markup pins — port as GPUI
headless render-tree snapshots where the harness (Kit `test-support` /
`#[gpui::test]`) allows, else as model/state tests.

- **Keyboard/focus/layers**: `keyboard-layout.test.ts`,
  `keyboard-layout-rebind.test.tsx`, `keyboard-interaction-routing.test.tsx`,
  `keyboard-section-ownership.test.tsx`, `keyboard-toggle-sidebar.test.ts`,
  `interaction-layers.test.ts`, `interaction-layer-replay.test.ts`,
  `interaction-layer-render.tsx`, `modal-integration.test.tsx`, `modal-dom.ts`,
  `host-dialog.test.tsx`, `esc-layering.test.ts`, `menu-shell-pure.test.ts`,
  `passive-tooltip.test.tsx`, `tooltip-mechanism.test.tsx`,
  `backdrop-dismiss.test.ts`, `enter-submits.test.ts`, `field-cycle` cases inside interaction suites.
- **Chat/session core**: `session-core.test.ts`, `chat-flow.test.ts`,
  `chat-markdown-streaming.test.tsx`, `chat-input-performance.test.tsx`,
  `chat-dev-render.test.tsx`, `chat-plugin-action-refresh.test.tsx`,
  `turn-recovery.test.ts`, `content-view-interaction.test.tsx`,
  `tool-content-interaction.test.tsx`, `session-context.test.tsx`,
  `session-width-settings.test.tsx`, `session-cache-hit-rate.test.ts`,
  `stats-meter-interaction.test.tsx`, `stats-cache-interaction.test.tsx`.
- **Composer/inputs**: `composer-actions.test.tsx`, `composer-attach.test.tsx`,
  `composer-tokens.test.ts`, `commit-input.test.tsx`, `path-input.test.tsx`,
  `file-path-chip.test.tsx`, `file-path-drop-zone.test.tsx`,
  `file-path-preload.test.ts`, `file-paths.test.ts`, `attachment-picker.test.ts`.
- **Question/practice/thinking**: `question-core.test.ts`,
  `pending-question-form.test.tsx`, `question-layout.test.ts`,
  `question-layout-dock.test.tsx`, `question-preview.test.tsx`,
  `question-tools.test.ts`, `malformed-question-recovery.test.ts`,
  `practice-flow.test.ts`, `practice-record.test.ts`, `practice-heal.test.ts`,
  `practice-agents.test.ts`, `coding-practice-flow.test.ts`,
  `reading-thinking-field.test.tsx`, `expand-by-default.test.tsx`,
  `thinking-default.test.ts`, `citation-thinking.test.tsx`.
- **Citations/selection/find**: `citations.test.ts`, `citation-chip.test.tsx`,
  `citation-actions.test.ts`, `citation-source.test.ts`,
  `citation-comment-editor.test.tsx`, `citation-layer-integration.test.tsx`,
  `selection-text.test.ts`, `selection-actions.test.ts`,
  `selection-toolbar.test.tsx`, `session-find.test.tsx` (dedicated Find suite)
  + Find cases in `content-view-interaction.test.tsx`.
- **Dock/layout/scroll**: `dock-height.test.tsx`, `dock-morph.test.ts`,
  `dock-switch.test.ts`, `dock-state-key.test.ts`, `pan-zoom.test.ts`,
  `plan-layout-refresh.test.tsx`, `answered-card-layout.test.tsx`.
- **Markdown/math/mermaid**: `render-markdown.test.tsx`,
  `render-streaming-math.test.tsx`, `host-markdown.test.tsx`,
  `host-markdown-math.test.tsx`, `katex-security.test.ts`,
  `repair-math-display.test.tsx`, `display-math-copy.test.tsx`,
  `code-ligatures.test.tsx`, `escaped-code-recovery.test.tsx`,
  `content-recovery.test.ts`, `tool-content-presentation.test.tsx`,
  `md-nobreak.test.tsx`, `markdown-export.test.ts`.
- **Plan**: `plan-blocks.test.ts`, `plan-tree.test.ts`, `plan-chip-toggle.test.tsx`,
  `plan-window.test.tsx`, `plan-layout-node-ids.test.ts`,
  `render-plan-block.test.tsx`.
- **Artifacts/demos/visuals**: `demos.test.tsx`, `demo-runtime-payload.test.ts`,
  `artifact-ui.test.ts`, `dispatch-card-elapsed.test.tsx`,
  `learner-images.test.tsx`, `learner-image-snapshots.test.ts`,
  `pdf-figure-annotation.test.tsx`, `image-processing.test.ts` (backend-adjacent).
- **Graph/chains**: `graph-canvas.test.ts`, `graph-view-filters.test.ts`,
  `graph-rename-labels.test.ts`, `graph-context.test.ts`, `clusters.test.ts`,
  `chain-navigation.test.ts`, `chain-navigation-ui.test.tsx`,
  `source-tree-drag.test.tsx`, `source-selection.test.ts`,
  `render-chain-table.test.tsx`, `render-graph-chrome.test.tsx`,
  `commit-positions.test.ts`, `graph.test.ts` (store-adjacent).
- **Notes import**: `notes-import.test.tsx`, `notes-import-queue.test.ts`,
  `notes-import-route.test.ts`, `notes-import-paths.test.ts`.
- **Settings/appearance/themes**: `settings-dialog-interaction.test.tsx`,
  `settings-body.test.ts`, `settings.test.ts`, `settings-pure.test.ts`,
  `settings-resolution.test.ts`, `settings-signal.test.ts`,
  `settings-store.test.ts`, `settings-admission.test.ts`,
  `theme-live.test.tsx`, `themes.test.ts`, `themes-api.test.tsx`,
  `appearance-chrome.test.ts`, `font-menu.test.tsx`, `reading-font-css.test.ts`,
  `button-custom-colors.test.tsx`, `light-surfaces.test.tsx`,
  `render-settings.test.ts`, `render-settings.test.tsx`, `prompt-segment-settings.test.tsx`,
  `models-settings-repair.test.ts`, `model-catalog-setup.test.tsx`,
  `file-access-settings.test.ts`, `cache-retention.test.ts`.
- **Dictation**: `dictation-flow.test.tsx`, `dictation-language.test.ts`,
  `dictation-picker.test.tsx`, `dictation-preference.test.ts`,
  `dictation-warm.test.ts`, `plugin-dictation.test.tsx`.
- **Home/sidebar/activity/setup/startup/update**: `render-sidebar.test.tsx`,
  `render-sidebar-folders.test.tsx`, `render-minimal-home.test.tsx`,
  `render-new-session.test.tsx`, `session-folders.test.ts`,
  `activity-feed.test.ts`, `activity-destinations.test.tsx`,
  `render-activity-dock.test.tsx`, `setup-dialog-interaction.test.tsx`,
  `render-startup-message.test.tsx`, `startup-messages.test.ts`,
  `render-update-banner.test.tsx`, `render-update-settings.test.tsx`,
  `automatic-updates.test.ts`, `byok-refusal.test.ts`, `events.test.ts`.
- **Electron/desktop**: `appearance-chrome.test.ts` (above),
  `attachment-picker.test.ts` (above), `desktop-api.test.ts`,
  `desktop-platform.test.ts`, `desktop-entry.test.ts`,
  `browser-service.test.ts`, `browser-service-lifetime.test.ts`,
  `browser-service-readiness.test.ts`, `desktop-dev-startup.test.ts`.
- **Plugins UI**: `plugin-ui.test.tsx`, `plugin-menus` (`plugin-menu-toggle.test.tsx`),
  `plugin-chrome.test.tsx`, `plugin-placements.test.ts`,
  `plugin-session-surfaces.test.tsx`, `plugin-surface-targets.test.ts`,
  `plugin-view*.test.*`, `plugin-question-*.test.*`, `plugin-problem-*.test.*`,
  `plugin-submission-*.test.*`, `plugin-renderers.test.tsx`,
  `plugin-markdown.test.tsx`, `plugin-tree.test.tsx`, `plugin-badge.test.tsx`,
  `plugin-button-colors.test.tsx`, `plugin-settings*.test.*`,
  `plugin-shortcuts.test.ts`, `plugin-shortcut-integration.test.tsx`,
  `plugin-knowledge-picker.test.tsx`, `plugin-worker-*.test.*`,
  `plugin-background-ui.test.tsx`, `page-surface-integration.test.tsx`.
- **Side thread**: `side-chat.test.ts`, `side-chat-cli-budget.test.ts`,
  `side-chat-delivery.test.ts` (backend-adjacent), plus dedicated UI suites
  `side-thread.test.tsx`, `side-thread-float.test.ts`,
  `side-thread-input.test.tsx`, `side-thread-stream.test.tsx`,
  `use-side-thread.test.ts`.
- **Dialogs**: `render-abort-turn-dialog.test.tsx`, `delete-node-dialog.test.tsx`,
  `host-dialog.test.tsx` (above), delete-session cases in sidebar suites.

New black-box tests the port needs (beyond porting cases):

1. GPUI headless interaction drives (Kit test-support / `#[gpui::test]`):
   Esc-snapshot layering, Tab field-cycle through real focus, question-dock
   arrow/space/confidence walks, chains tree nav, menu walks — asserting
   entity state, not pixels.
2. Streaming transcript harness: feed recorded wire-event fixtures (from
   `tests/fixtures/` golden data) through `SessionModel` + markdown builder;
   snapshot the element tree per settled part; assert no re-layout of settled
   parts (measure cache hits) and repair-on/off equivalence with TS corpus.
3. Dock machine property tests: fold/reserve/mute invariants from
   `dock-height`/`dock-morph` suites ported as pure tests over the Rust
   geometry functions with synthetic measurements.
4. Webview spike gate (`gpui-webview` 0.12.0): sandboxed inner-iframe bridge
   (resize clamp `80..=2400`, default `360`, error chip, send-to-teacher,
   `details.ui.inverted`, Escape relay) + `gpui-fast` overlay z-order on
   macOS/Linux + Windows `set_visible(false)` hide-under-overlay + Linux Niri
   XWayland (`WindowingModes::X11`) vs native Wayland + detached demo window —
   must pass before demo parity is claimed.
5. Math & Mermaid corpus: run `katex-security`, `render-streaming-math`,
   `repair-math-display`, and Mermaid+TeX fixtures through **RaTeX** (`0.1.16`)
   and **`merman`** (`0.12.0`, `math` + `draw-list`), asserting `trust: false`
   blocking, `\land`/`\implies` chains rendering, inline baseline alignment,
   dark/light theme re-tint, and `<2 ms` cached formula latency.
6. Graph determinism & Plan DAG parity: `lh-core::layout` (`d3-force` port)
   loads settled golden ledgers with zero movement and matches TS drag-settle
   equilibrium; `dagre` `0.1.2` (`tie_keep_first`) matches `plan-layout-node-ids`
   box coordinates; camera persistence key semantics preserved.
7. Theme parity: verify all 11 built-in presets + custom JSON import/export +
   12 color overrides map accurately into `gpui_component::ThemeColor` +
   `LhThemeExt`, with `theme.focus_ring == false`, `accent == shiftHex(surface, ±14)`,
   and WCAG contrast ink (`#e5e5e5` vs `#1a1a1a`).
8. Platform matrix (manual + CI where possible): macOS traffic-light gutter
   at zoom ladder extremes, Windows WCO reserve & `WebView2` overlay hiding,
   Linux Niri XWayland/Wayland drag bands + sidebar widen, external-link scheme
   drops, file drop directory marking.
9. Dictation replay: recorded PCM → fake Deepgram WS server asserting
   deferred-flush, finish-before-submit, 256-frame queue, 1-reconnect, Esc
   discard (audio quality itself is manual/device testing).

---

## Review log (Gemini 4 Neon)

### Corrections (old → new, with verified sources)
- **Webview availability (§3.1, §3.3, §3.4, §4, §5):** Draft claimed "no GPUI
  webview element verified" and proposed raw `wry 0.58.2 + tao` child windows →
  Corrected to **`gpui-webview` `0.12.0`** (verified in
  `longbridge/gpui-kit/crates/webview/{Cargo.toml,README.md,src/lib.rs,src/linux.rs}`,
  wrapping upstream `wry 0.57.3`, with `gpui-fast` overlay composition on macOS
  & Linux X11/XWayland, explicit `WindowingModes::X11` error on Linux Wayland,
  and non-clipping scroll caveats).
- **Mermaid Rust renderer (§3.1, §3.3, §4, §5):** Draft claimed "No verified
  Rust Mermaid renderer" → Corrected to **`merman` `0.12.0`** (MIT OR
  Apache-2.0, 425k downloads on crates.io, Mermaid 12.4.1 parity, 34 diagram
  families, built-in RaTeX `math` labels, `DrawList v1` native GPU replay,
  `Theme v2`; verified also `mermaid-rs-renderer` `0.3.1` MIT as leaner
  runner-up).
- **Math rendering (§3.3, §4, §5):** Draft listed `katex-rs 0.4.0` (HTML/MathML
  only, requiring a custom MathML layout engine) or webview rasterization →
  Upgraded to concrete recommendation **RaTeX** (`ratex-parser` / `ratex-layout`
  / `ratex-svg` / `ratex-render` `0.1.16`, MIT, >500k downloads, pure-Rust
  KaTeX-compatible display list/SVG/raster, also shared with `merman`'s `math`
  feature; `latex_rust` `3.0.3` and `mitex 0.2.4 + typst 0.15.1` documented as
  fallbacks).
- **`gpui-kit` `Input` atomic chips (§2.10, §3.8, §4):** Draft marked
  `PathInput` chip support as unverified and planned a custom rope editor from
  scratch → Verified **`gpui-base/src/input/base/inline_tokens.rs`** and
  **`gpui-component/src/input/token.rs`** (`InlineToken`, `InlineTokenSpan`,
  `InputContent`, `InputToken`) natively implement atomic UTF-8 byte-range
  inline tokens over `Input`/`Textarea`.
- **Transcript find/citation highlights (§2.10, §3.3, §4):** Draft claimed
  CSS `::highlight` had no GPUI equivalent → Verified
  **`gpui-base/src/text/range_highlight.rs`** (`RangeHighlight`, `RenderedText`,
  `TextViewState::set_range_highlights`, `reveal_range`, `selected_source_range`).
- **Settings dialog path & line count (§2.6):** `settings-dialog.tsx`, 588 lines
  → `components/settings/settings-dialog.tsx`, 587 lines.
- **Compaction & extraction chunk rounding vs flooring (§2.6):** Draft said
  "rounded" without distinguishing UI vs server → Clarified UI commits via
  `Math.round` (`components/settings/agent-section.tsx:951`,
  `appearance-section.tsx:617`) while server sanitizer floors loaded JSON via
  `Math.floor` (`src/core/settings.ts:902,919`).
- **Graph physics vs dagre (§3.3 #4, §4):** Removed `forceatlas2` suggestion
  (`src/core/layout.ts:7-9` explicitly rejected FA2) and fixed the knowledge-graph
  design as a pure-Rust `d3-force` port (`lh-core::layout`), keeping `dagre`
  `0.1.2` strictly for the Plan DAG.
- **Backend / Pi alignment (§3.2, §5):** Aligned §3.2 live-turn ingestion and §5
  with `07-architecture.md` (in-process `lh-server` over `tokio` 1.54 + optional
  `axum` `lh-http`, Node Pi sidecar behind `lh-server`, `pdfium-render` in
  `lh-media`, `cargo-packager-updater`).

### Additions
- **§3.1:** Complete verified `longbridge/gpui-kit` `0.12.0` workspace crate
  table (`gpui-kit`, `gpui-base`, `gpui-component`, `gpui-webview`,
  `gpui-kit-assets`, `gpui-component-macros`, `gpui-fps`, `gpui-shell`) and
  `gpui-fast` (`0.1.20`) vs `gpui-pre` (`=0.3.15`) feature alignment rule.
- **§3.3:** Six concrete, justified rendering recommendations with Milestone 0
  spike criteria (RaTeX math, `merman` Mermaid, `dagre` 0.1.2 Plan DAG,
  `d3-force` knowledge graph, `TextView` + `lh-ui-md` streaming Markdown,
  `syntect` + `two-face` code highlighting).
- **§3.4:** Full `gpui-webview` `0.12.0` architecture covering placement (inline
  preview + docked right split pane / modal sheet), scroll clipping, `gpui-fast`
  z-order + Windows `WebView2` overlay hiding, focus/Escape IPC handoff,
  inner-`<iframe sandbox="allow-scripts">` bridge (`80..=2400` clamp, default
  `360`, error chip, send-to-teacher, invert, download), deferred plugin HTML
  path, and Linux Wayland / Niri compositor strategy (`WindowingModes::X11` via
  `xwayland-satellite` vs native Wayland + detached GTK/Wry window).
- **§3.5:** Complete 26-row mapping table of LearnHarness's 12 `THEME_COLOR_KEYS`
  and 26 CSS custom properties (`src/core/themes.ts:258-287`, `docs/themes.md`)
  onto verified `gpui_component::ThemeColor` fields + `LhThemeExt` (`lh_accent`,
  `lh_line_strong`, `lh_ink_strong`, `lh_ink_italic`, `lh_ink_code`), plus
  `theme.focus_ring = false` and `ScrollbarMode::Scrolling`.
- **§3.8:** Exhaustive LearnHarness UI group → verified `gpui-kit` `0.12.0`
  component mapping table (every group from §2 mapped to verified exported types
  or `"custom element"` with rationale).

### `*(verify)*` marks resolved
- `@rive-app/react-webgl2` (§1): verified in `package.json:39` only, zero code
  imports/usages anywhere.
- `COMMUNITY_README_IMAGE_COUNT` (§2.6): verified `= 12`
  (`src/core/community-catalog.ts`).
- `MessageBranch*` (§2.10): verified defined only in
  `components/ai-elements/message.tsx`, unused elsewhere.
- `shimmer.tsx` & reduced-motion (§2.10, §2.11): verified `app/globals.css:645,
  669,693,834` covers braille/settings-pop/graph-chrome/lh-card-enter; `shimmer.tsx`
  and Tailwind `animate-spin` have no reduced-motion rules; verified `gpui-base`
  detects OS reduced-motion via `ashpd` (Linux), `NSWorkspace` (macOS), and
  `SystemParametersInfoW` (Windows).
- `field-cycle.ts` draft chain (§2.10): verified `components/new-session.tsx:127`
  (`useFieldCycle(cycleComposer)`, composer only).
- `lib/bounded-form-data.ts` (§2.10): verified exports `FormBodyLimitError` and
  `readBoundedFormData(request, maxBytes, signal?)`.
- CodeBlock line numbers (§3.3 #6): verified `components/md-blocks.tsx:245-258`
  (`lineNumbers = !/\bnoLineNumbers\b/.test(meta)`, `startLine=N`).
- `gpui_platform` crates.io 404 (§3.1): resolved — `gpui-kit` pins
  `gpui-pre-platform =0.3.15` / `gpui-fast-platform 0.1.20`.
- Kit `Tooltip` timing configurability (§3.8): verified `gpui_base::TooltipDefaults`
  already defaults to `500ms` show delay and `300ms` grace period, and exposes
  `.with_show_delay()` / `.with_grace_period()` / `.with_move_transition()`.
- Kit `MessageScroller` API (§2.11, §3.8): verified `MessageScrollerState` wraps
  `ListState` with `FollowMode`, `is_following_tail()`, `is_scrolled_up()`,
  `scroll_to_end()`, `scroll_to_item()`, `scroll_to_offset()`, `remeasure_items()`.
- Kit window drag / titlebar API (§3.7): verified `TitlebarOptions`,
  `WindowControlArea` (`crates/component/src/title_bar.rs`).
- §6 test filenames: verified `enter-submits.test.ts`, `turn-recovery.test.ts`,
  `session-find.test.tsx`, `tool-content-presentation.test.tsx`,
  `render-settings.test.ts` + `render-settings.test.tsx`, and dedicated
  side-thread suites (`side-thread.test.tsx`, `side-thread-float.test.ts`,
  `side-thread-input.test.tsx`, `side-thread-stream.test.tsx`,
  `use-side-thread.test.ts`).

### Remaining items requiring Milestone 0 spikes (could not settle statically)
- Exact Niri compositor behavior of `gpui-webview` under `WindowingModes::X11`
  (`xwayland-satellite` + `gpui-fast` overlays + HiDPI + drag-drop + 60px drag
  bands) vs native Wayland + detached GTK/Wry demo window.
- `Escape` and global shortcut (`Mod+K`/`Mod+B`/`Mod+,`) handoff and IME
  behavior when keyboard focus is inside `WKWebView` / `WebView2` / `WebKitGTK`.
- `MessageScroller` exact pixel bottom-distance hooks vs LearnHarness's
  `COLLAPSE_DIST=96` / `EXPAND_DIST=16` and 400ms growth-mute law.
- Multi-message transcript drag-selection across adjacent `TextViewState` rows.
- RaTeX `0.1.16` macro/security edge cases vs KaTeX `0.18.2` test corpus and
  `merman` `0.12.0` compile time on the 2-core laptop.
- `cpal` audio capture quality without browser echo-cancellation DSP and exact
  resampler crate (`rubato`) version check.
