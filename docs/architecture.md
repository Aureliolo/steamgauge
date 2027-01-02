# Architecture

How the parts of SteamGauge fit and the rules they keep, for anyone changing it.

## The parts

| Part | What it is |
|---|---|
| `crates/steamgauge-app` | The one binary, `steamgauge`: the Tauri window when opened with no arguments, the command line when given any, and the MCP server. |
| `crates/steamgauge-core` | Everything that knows nothing about a window: crawling, splitting, reading, counting, the report and the updater. |
| `crates/steamgauge-site` | The documentation site, written from the program's own tables. |
| `training/` | Python that trains, measures and exports the reader. [`training/README.md`](../training/README.md) gives the order. |
| `reference/` | The labelled claims, the category sheet, the benchmark keys and the reader sizes table. |
| `tools/` | The browser checks of the window, the report, the gold page and the site, and the release scripts. |

## A claim

- **Rules split a review into claims**, in `claims.rs`. No model splits.
- **A claim is the bytes it covers.** A label, a reading row, a draw and a person's answer each
  carry the span (`claims::Span`) and nothing else. A label's span counts bytes in the kept text.
  Against a download that reads differently, a label is on the one claim holding its kept words.
- **No version stamp.** Whether this build still cuts a claim at a span is answered by splitting
  the review again.
- `claims::words_at` is the one way a stored span becomes text, and `claims::is_not_a_claim` the
  one test for an empty piece. Every draw, ingest and export uses both.
- Two labels are of one claim where they name the same bytes of the same review. An index is read
  only where a labeller's or a person's answer is filed.
- **Labelled text is kept** in each game's `reviews.jsonl`, since a review can be edited. A later
  draw that meets an edited copy is refused. A review kept under censor marks is cut from its
  kept copy when it is drawn again. A review kept from a later capture than its draw is rebuilt
  from its samples by `restore-drawn-text`, and left as kept where that cannot be done whole.
  `uncensor-kept-text` puts the web API's text over a review kept under censor marks and moves
  its labels to their claims in it. Where the splitter cuts the plain text otherwise, a label
  follows the claim of its own characters and is dropped where there is none. It also writes the
  kept text into every sample claim that holds marks, and `export-training` does the same when it
  reads a sample.
- **A published label is cut from the kept text.** `export-review-facts` fingerprints the kept
  text and lists its censor marks, and `publish.py` puts the kept text up beside the labels,
  held to that fingerprint. A label whose words the kept text does not hold at
  its bytes is not published, nor is a label on a review with no kept text. Every other label is,
  one the splitter no longer cuts there included.
- **After a splitter change**, labels at spans the build no longer cuts are left out of
  measurement and training, and counted. A label whose words the kept text does not hold at its
  bytes is left out the same way, under its own count. The library is then read again.

## Downloading

- Reviews come from Steam's `IUserReviewsService/GetAppReviews`, with the census arguments in
  `input_json` and Valve's default filters overridden. No key.
- A crawl is planned in date windows, and each window is walked again while it falls short of
  Valve's count. A window still short after every walk keeps and counts what it served, and the next
  crawl of the game walks it again. Before it plans, a crawl asks Steam for its newest edit and
  keeps that stamp in `state.sqlite`. It keeps the reviews written up to that edit and records
  `walk_from_unix` one second past it, so the first sweep brings in what came after. A capture is
  Parquet shards written once and never changed. A crawl holds a lock on `crawl.lock` in the game's
  folder while it runs. A second crawl of the game is refused meanwhile, whichever program starts
  it.
- A **sweep** walks in last-edit order back to the previous watermark into `sweep-*.parquet`.
  The newest copy of an edited review among the whole sweep files counts, and a sweep's record
  counts the reviews only those files hold from them. A sweep counts a review as new where
  no sweep file the record has reached holds it. A sweep holds a lock on `sweep.lock`
  in the capture while it runs. A second sweep of the game is refused meanwhile, whichever
  program starts it. The file is named for the sweep's start, which is at least a second past the
  last recorded sweep's and every sweep file's. A sweep records the next watermark as
  `walk_from_unix`: the later of the one it walked from and the earlier of its start and the
  newest edit on the first page Steam served it. A sweep that neither reaches its watermark nor
  is served about what Valve counts is walked again, and one still short keeps the watermark it
  walked from, so the next sweep covers the same ground. It writes no copy a recorded sweep
  already holds.
  A sweep asks Steam its totals before it walks, so a sweep refused them writes no file.
- A game's newest download is the latest one with a `crawl.json`. One still being fetched is read
  only where the game has no other.
- Every file is written beside its place and renamed when whole.
  A job that writes in a game's folder holds a shared lock on its `writing.lock` meanwhile, and
  removes its own unfinished or replaced files under that hold.
  A removal the person asks for, of a game or a part of it, takes that lock alone, is refused
  while a job holds it and leaves every lock file. Across every game, a refused game is left and
  named.
  Every writer of `crawl.json` sets its own fields and keeps the rest.
  A crawl and a name lookup read and write it under the sweep's lock, and are refused while
  another job holds it.
  Every lock file a job takes, here and in a model's or a preparation's folder, is let go as its
  job ends, even while a program started meanwhile still
  holds a copy of the open lock file, as one does on macOS and Linux until it has loaded.
- Developer posts come from `ISteamNews/GetNewsForApp`, titles and dates only, in
  `announcements.json`. `updates::is_update` decides which are updates.
- Whether the store lists a game as VR-only is kept in `game.json`, and the labeller and reader
  are both told. A download asks the store and goes on without an answer. A read asks for a game
  that has none, and leaves that game out where the store is still silent.
- The library is under the local app data folder. `STEAMGAUGE_DATA` moves it.
  A debug build sends its Steam and release-page requests to the origin `STEAMGAUGE_STAND_IN`
  names, which the command tests use, and a release build holds no read of it.
- **Every pass reads the current format only.** `current_format` converts what an earlier release
  kept, once, and removes what it cannot express rather than guess. A file it rewrites keeps the
  time it was written, which a game's vectors and themes are held to.

## Reading

- The reader is a half-precision ONNX graph run through ONNX Runtime: DirectML on Windows, Core ML
  on macOS, the processor otherwise.
- It reads each claim inside a window of its review centred on the claim, as a labeller does. A
  VR-only game's window opens with "Played in a VR headset."
- Claims are sorted by length in windows of 16,384 and read in batches of 256. A fresh reading at
  a fixed batch size is the same to the bit, and records the batch size.
- Below full card time a read runs each whole batch and then rests. Its readings are the ones a
  read at full card time gives.
- **Reading again** keeps the answers of every review whose text and spans are unchanged, by a
  fingerprint of its text. They come from the newest download of the game holding a reading by
  the same reader and rules. `read --afresh` and a new reader read every claim.
- A read of one language takes a review's Steam tag in any case, and is refused where no review
  of the download has it.
- On a card the search encoder and reranker run only at fixed shapes, at 64, 128, 256 or 512
  tokens. DirectML prepares itself again for every new shape.
- An answer is cached by review text, claim position and language.
- **Abstention**: a claim is answered only when its top probability clears its subject's line and
  its language's. Both are fitted out of fold to keep three in four right. The figures a reader
  carries score each game at lines fitted without it, and the reader ships lines fitted on every
  game.
- A language with fewer than 100 labelled claims has no line and declines.
- `steamgauge recount` replays stored readings through the counting without the model. It refuses
  a reading this build would cut differently. A reading holds the day its game was read, which a
  recount keeps and an export names.

## Counting

- The headline is the **mention rate**: the share of reviews raising a subject. Every other
  percentage names its denominator, and every rate carries a 95% interval.
- A share a person reads follows one rule, in `figure_text.rs` for the core and `share` of
  `ui/common.js` for the window. A share the window is not sent reads as a dash. From 10% to 90%
  it reads in whole points. Nearer the ends it keeps a tenth, and it reads "<0.1%" or ">99.9%"
  short of 0 or 100%. A rate and its interval's ends are written at one precision: a tenth where
  any of them reads with a tenth, or where whole points make the ends read alike. Where tenths do
  too, the interval is left out. The measuring commands, the accuracy page and the one figure How
  it works quotes from it write one decimal, and the CSV and JSON exports and the assistants' tools
  give the raw value.
- A game with 40 labels or more also gets a **corrected share**, adjusted for the reader's
  measured errors on those labels.
- **Words that stand out** are compared with log-odds within each review language and pooled by
  inverse variance. A subject's own name is left out.
- Chinese is cut by `jieba-rs`, Korean by stripping particles and endings, and Japanese into
  character pairs.
- **Themes** group a subject's claims on one side by meaning, over the search vectors. A theme
  starts from the claim with the most others at cosine 0.75 or more.
- Two themes whose centres reach 0.9 merge. Past 3,000 distinct claims, a subject is grouped on a
  hashed sample.
- A theme needs five reviews, and a subject keeps eight a side. `themes.json` holds them for one
  reading and encoder.
- **The paragraph** is written from the themes by Qwen3-4B-Instruct-2507 with int4 weights. It is
  decoded greedily in `writer.rs` on the processor, because DirectML runs it slower and wrongly.
- A sentence with a number or quote the themes do not hold is dropped, and fewer than two left
  means no paragraph. `paragraph.json` holds it for one set of themes and one writer.
- A game's vectors, themes and paragraph name every file of the model that made them, by its
  pinned hash. After a model release they are not read, and the game is prepared again.
- A preparation holds a lock on `meaning/preparation.lock` in the capture while it runs. A second
  preparation of the capture is refused meanwhile, whichever program starts it.
- `figure_text::thousands` in Rust and `whole` in the window write a count with a comma between
  thousands, and no other function does. A whole number a person reads goes through them, whatever
  its unit. A file a program reads keeps the raw number, and so does a check's own output under
  `tools/`.
- Training's tools print a whole number with a comma between thousands, by Python's `{:,}`. The
  cards and the index of runs they write keep the number as it stands.

What counts as a change:

| Comparison | Floor | Bar |
|---|---|---|
| What moved lately: the last three months against the twelve before | 100 and 300 reviews | 3 standard errors and 2 points |
| Either side of an update, 28 days each | 100 reviews a side | 3 standard errors and 2 points |
| One kind of reviewer against the rest | 100 reviews | 4 standard errors and 2 points |
| New reviews since the last look against the year before | 100 and 300 reviews | 4 standard errors and 2 points |

The bar rises with how many shares a comparison tests, so chance clears it on fewer than one game
in thirty.

- **A group with each game the same** (`group.rs`) takes the mean of the games' rates. Praise and
  complaint count only games where at least 30 reviews raise the subject.
- **A group with every review the same** adds the counts and gives Wilson's interval. A game not
  read yet enters no figure and is named as left out.
- Where fewer than 30 reviews raise a subject, Compare and a group's page hide its praise and
  complaint. The person can turn **thin splits** on.

## The window

- **No command touches the disk or the network on the window's thread.** A command is async, or
  marked `#[tauri::command(async)]`, and a test fails on any other that is not named as reading
  only memory.
- **The library's per-game facts are held in memory**: what the shelf, the cockpit, the "since"
  lines and the storage total need from a game's `crawl.json` and `reading.json`, and its bytes
  on disk. They load once in the background when the window opens. A later call reads again only a
  game whose latest snapshot, or whose `crawl.json`, `embeddings.parquet` or `reading.json`
  modified time, changed, so a change from the command line shows while the window is open. A
  finished job refreshes its game at once, and a game Storage removes files from is measured again.
- **The library is brought to the current format once per app version**, in the background. The
  library's `current-format-version` file records the version it last ran for. A command that
  needs the library waits for it off the window's thread.
- **An error names no command line**, since the window and an assistant see the same sentence.
  `text` in `ui/mod.rs` words what a game is missing for both.
- A page that reopens shows what it showed last, then refreshes.
- It opens on a **cockpit** of what moved since the last look, which `last-seen.json` in the
  library keeps.
- **Jobs run on four lanes**: downloads and updates, reads and preparations, the writer's
  paragraphs, and files. Each lane runs one job at a time, and no job starts on a game another job
  is using or waiting for. On the reads and preparations lane a read that can start goes before a
  preparation, so a run of reads keeps the reader on the card and the preparations then follow on
  the search encoder. A preparation ends by queuing the paragraph as its own job, so the card goes
  on while the processor writes. A
  report uses every game in its list. A Steam check or a model fetch uses no game, so no game holds
  it back. Removing a game's files holds the game as a job does.
- A model's folder is fetched into by one fetch at a time, in the window or on the command line.
  A second fetch waits on the folder's `fetch.lock`, then uses that copy. Removing a model takes
  the same turn and leaves `fetch.lock`.
- A fetch notes the hash it found beside each model file, as `model.onnx.sha256`. A file whose
  note names another hash is of another release and is fetched when first needed. A preparation
  fetches until every file's note names its pin. A file of the pinned length with no note
  (fetched before notes existed) counts as missing until it is hashed once, off the window's
  thread, when the app opens: the note then names its pin or the hash found, and a mismatch is
  fetched in full.
- A game's reading is current when it was read by the pinned reader's `run_id`, which the build
  holds beside the pins, so a new build lists older readings before its reader is fetched.
- The reader in the app's model folder follows the build's pins, in the folder named for its
  size. A copy with a file missing, or of another release, is fetched when first needed. A
  reader anywhere else is never fetched over.
- Stop drops a download, a Steam check and a model fetch where they stand. A fetch that does not
  finish leaves no half file, and the files it finished are kept.
- A job is named as the store names its game, never by its number.
- While a read is on the card, the next read the lane would take has its reviews loaded, its
  claims split, its kept answers looked up and its batches tokenised on the processor, and it
  takes that over when it starts. Its readings are those of a read on its own, to the byte.
- The reader, the search encoder and the reranker are let go after two minutes unused. The card
  holds the reader or the encoder, never both. A fetch that downloads a search model lets go of
  the encoder and the reranker, so the next use loads the new files.
- The app's own jobs (updates, Steam checks) pause while a job the person started runs.
- Updates run only while the app is open, minimised included, from a loop in the core. Steam is
  asked every hour, six hours, day or week, as Settings chooses.
- **The window's content policy keeps every network address out of the page.** The core fetches
  what the window shows and opens save dialogues itself.
- **Export** writes CSV (UTF-8 with a byte order mark, formula injection escaped) and JSON with a
  `README.txt`, by the page's own floors.
- Every page is held to WCAG 2.2 AA in light and dark and at its narrowest width.
- Every page fills the window beside the sidebar, with no fixed width. Wide content goes into
  columns, and only a paragraph keeps a reading measure.
- Every page has a labelled entry in the sidebar list. A click on the name or logo is never the
  only way in.

## Assistants

- **The open app is the MCP server.** A tool is a window command under the same name, or answers
  several: `library` covers the cockpit's rows of games, `about` the newer release, and `queue`
  queues reads, updates and exports that lack a language, a game or a path. A test fails on a command
  no tool covers.
- **A tool is marked read-only only if it changes nothing of the person's and opens nothing**, and
  destructive if it deletes what was there.
- **`steamgauge mcp`** lists the tools itself and hands each call to the open app. Its socket is a
  randomly named pipe on Windows, or sits in a mode-700 folder elsewhere.
- **The prompts** (`prompts.rs`) are text alone, so they answer whether the app is open or not. A
  test fails on a prompt that names a missing tool.
- **Nothing starts the app but the person**, and closing the window closes it. A call the app
  closed during is reported, never sent again.
- **An update never closes an assistant's `steamgauge mcp`**, which keeps its version's tools until
  restarted. On Windows the setup moves files still in use aside into `replaced`.
- **HTTP** answers on 127.0.0.1 behind a 256-bit bearer token. It refuses any `Origin` header and
  any `Host` but `127.0.0.1` or `localhost`. A new token on the same port is taken up by the server
  already listening, and each request is checked against it.
- **An export is queued only to a full path**, since a relative one would be taken from the app's
  working folder.
- **Clients are rows of one table** (`clients.rs`), each from that client's own documentation of
  its user-wide file. On Windows, Claude Desktop installed as a package opens its own copy under
  `%LOCALAPPDATA%\Packages\Claude_*\LocalCache\Roaming\Claude` where that copy exists, so that file
  is the one read and written.
- **Writing keeps the rest of the file.** JSON with comments goes through `jsonc-parser`, TOML
  through `toml_edit`, and YAML through `yaml-edit` with the entry on one line in flow style. A
  symbolic link stays one, its target taking the change, and a file keeps its mode.
- **Every write is checked**: a strict parser reads both texts, and the new must be the old plus
  the entry. A file that does not parse is refused.
- Claude Code rewrites its own file while it runs, so it is changed through `claude mcp add
  --scope user` and read back to confirm.

## Updates and releases

- **No signing key exists**, and every signature is Sigstore's, keyless and tied to the release
  workflow. [SECURITY.md](../.github/SECURITY.md#updates-from-the-window) lists what Update now checks.
- The app reads GitHub's `releases/latest` redirect without following it. `newer-version.json`
  keeps when it last asked and what GitHub named.
- What each release changes is the "In what you download" section of its notes, fetched only
  when About lists it. `opened-version.json` keeps the last two versions the app opened as.
- The window opens SteamGauge's own pages by their exact addresses only. Every other address it
  opens is a Steam page or a release page.
- **An update writes `verified-install.json` before installing.** It keeps the running version's
  record beside the new one. About calls a build checked only where a record names the running
  version.
- Update now installs nothing while work the person started is queued or running, and looks again
  right before it installs.
- About lists dependencies from the `THIRD-PARTY-NOTICES.txt` beside the program and opens that
  file in the system's viewer.
- **Below 1.0**, a release that renames a command, tool, option or setting raises the minor
  version, and anything else the patch. Pre-release versions are refused.
- [The release runbook](../.github/release-process.md) covers how a release is cut and built.

## Labels and measurement

- Labels are written by Claude models from one category sheet, whose hash is recorded on every
  label. A second labeller reads part of every set blind, and every held-out game in full.
- A review its writer deleted from Steam leaves every set, and `replace-deleted-reviews` hands
  out the next review of its draw in its place. A `retrieved` place goes to the keyword draw. A
  `declined` place in a game the library holds no reading of goes to the random draw.
- The published dataset holds one label per claim, chosen as the training export chooses it, and
  keeps a label on a span the splitter no longer cuts, which the training export leaves out.
- Games are split into training, validation and held-out by a hash of their app ID. The held-out
  games choose nothing, and every public figure is theirs.
- Teaching draws (`declined`, `rare-claims`, `retrieved`, `multilingual`) never count in a
  prevalence figure, and are refused for any game outside training.
- [Training](../training/README.md#how-a-change-is-judged) says when a change is an improvement.

## Names

Nothing is named by an incremented number. A training run is named for its encoder and label
count, and a label set by its fingerprint. The sheet is named by the hash of its text.
