# MCP tools

Every prompt and tool the app's MCP server offers. A tool marked "Only looks" says so to the
assistant, and some assistants then use it without asking you first.

## Prompts

Requests you pick from your assistant's own list, such as the commands Claude Code shows under
`/`.

<!-- steamgauge-site: prompts -->

### `what_players_say`

**What players say about a game.** What a game's players praise and criticise, from every one of its
Steam reviews. The game is downloaded and read first where it has to be.

- `game`, required: The game: its name, its Steam store link or its app id.

### `compare_games`

**Compare games.** Where the players of two or more games differ, subject by subject. Each game is
downloaded and read first where it has to be.

- `games`, required: Two or more games, by name, Steam store link or app id, separated by commas.

### `around_an_update`

**How players took an update.** What moved in a game's reviews in the four weeks after one of its
developer's updates against the four weeks before.

- `game`, required: The game: its name, its Steam store link or its app id.
- `update`: The update, by its title or date as Steam lists it. The newest when none is given.

<!-- steamgauge-site: end -->

<!-- steamgauge-site: tools -->

## The library

### `overview`

Sums up the whole library: what changed since the person last looked, running jobs, games not read
or with new reviews, and what this machine reads with. Start here for news across games. library
lists every game, and since_last_look covers one. Only looks.

### `library`

Lists every game kept, with the library folder: how far each has got (downloaded, read), its
figures, its latest change, its groups and whether Steam has new reviews. Use it for games already
here, and find_games for games on the store. Only looks.

### `find_games`

Searches the Steam store by name and gives matching games with their app ids. Use it to get the app
id other tools need. library lists the games already kept. Only looks.

- `words`, required: A game's name, or part of it.

### `look_up`

What the Steam store says about a game now: its name, how many reviews it has and their verdict.
Only looks.

- `app_id`, required: The game's Steam app id.

### `art`

Gets a game's header picture from the Steam store, as an image, and keeps it on this machine. Use
look_up for the store's figures instead. Only looks.

- `app_id`, required: The game's Steam app id.

### `groups`

Lists the person's saved groups of games, each with its name and app ids. group_reading gives what
players of one group say, and save_groups changes the groups. Only looks.

### `save_groups`

Replaces all the person's groups of games with the ones given, so a group left out is deleted. Read
them with groups first. Nameless and repeated names are dropped.

- `groups`, required: Every group, as `groups` gives them. A group left out is deleted.

### `since_last_look`

What moved in one game since the person's last look at its page, or at the cockpit if they never
opened the page, as it stood when the app started. A look during this run, theirs or by looked,
counts from the next start. Gives the reviews downloaded and read since and the figures that clearly
moved, or null if there was no look. Use it for what is new to them in one game, overview for every
game, before_after for the weeks around a developer update, and game_updates to list those updates.
Only looks.

- `app_id`, required: The game's Steam app id.

### `looked`

Marks a game's page, or the cockpit when no game is named, as seen now. Notifications count from
this look at once, but overview, since_last_look and the cockpit only from the next app start.

- `app_id`: A game's Steam app id, or none.

### `show`

Brings the app's window to the front on one page, so the person sees it. Use it to put a result in
front of them. game, subject and search need app_id. subject also needs subject, and search needs
query. compare needs app_ids, and group needs group. Other pages need only page.

- `app_id`: The game, for a game's page, a subject or a search.
- `app_ids`: The games to compare.
- `group`: The group's name, as `groups` gives it.
- `page`, required: Which page of the window to show.
  - `cockpit`: What moved, what is running and what needs a look.
  - `library`: Every game kept.
  - `finder`: Finding a game on Steam to add.
  - `settings`: How the app runs.
  - `assistants`: The AI assistants it is added to, and the HTTP server.
  - `storage`: What the library and the models take on disk.
  - `about`: This copy's version and the newest release.
  - `game`: One game's page. Needs `app_id`.
  - `compare`: Games side by side. Needs `app_ids`.
  - `group`: What players say across one group of games. Needs `group`.
  - `subject`: The reviews behind one subject of a read game. Needs `app_id` and `subject`.
  - `search`: A search of a read game's claims. Needs `app_id` and `query`.
- `query`: The words to search a game for.
- `side`: "praise", "complaint" or "neutral", to open a subject on one side.
- `subject`: The subject's id, as `reading` gives it.

## A read game

### `reading`

A read game's figures: every subject, how often players raise, praise and criticise it, and the
terms that stand out. Where the game is prepared for search by meaning, also the writer's paragraph
and the themes said most widely on each side. Monthly figures, kinds of reviewer and languages come
when asked for. Only looks.

- `app_id`, required: The game's Steam app id.
- `languages`: Also the languages the reviews are written in.
- `months`: Also how the figures move month by month.
- `themes`: How many themes on each side, the most widely said first, 10 by default. `claims_behind`
  with a theme gives the reviews behind one.
- `who`: Also the kinds of reviewer, and where each differs from the rest.

### `claims_behind`

A page of the claims behind one subject of a read game, each with its review. It can narrow to one
side, term, kind of reviewer or theme. Use it to read what players say on a subject that reading
lists, search_game to find a word or phrase, and who_wrote for figures that compare kinds of
reviewer. Only looks.

- `app_id`, required: The game's Steam app id.
- `count`, required: How many claims to give.
- `from`, required: How many claims to skip, for the next page.
- `side`: "praise", "complaint" or "neutral", for one side only.
- `subject`, required: The subject's id, as `reading` gives it.
- `term`: Only the claims using this term, as `reading` lists under the subject.
- `theme`: Only the claims of one theme, by its place among the subject's themes on `side`, as
  `reading` gives it.
- `who`: Only one kind of reviewer's claims.

### `search_game`

Finds the claims of a read game that contain the words given, counted by side and subject, and gives
one page of them. Use it for a particular word or phrase, search_by_meaning for an idea worded
differently, and claims_behind for a whole subject. Only looks.

- `app_id`, required: The game's Steam app id.
- `count`, required: How many claims to give.
- `from`, required: How many claims to skip, for the next page.
- `query`, required: The words to find.
- `side`: "praise", "complaint" or "neutral", to page through one side only.
- `subject`: A subject's id, to page through the claims filed under it only.

### `who_wrote`

Compares how two kinds of reviewer of one read game write about each subject, or one kind against
everyone else. Take the kinds from reading with who set to true. Use compare to set games side by
side instead. Only looks.

- `app_id`, required: The game's Steam app id.
- `others`: The kind to set them beside, or none for everyone else.
- `these`, required: The kind of reviewer to look at, one of the kinds `reading` lists under `who`.

### `induced`

Lists things players of a downloaded game talk about that the fixed subjects of reading do not name,
with quoted reviews. An empty list means this copy has none for the game, which is usual. Only
looks.

- `app_id`, required: The game's Steam app id.

### `game_updates`

Lists the updates a game's developer has posted on Steam, as fetched by the game's last download or
update job, with each update's id, title, date and link. Pass an id to before_after to see what
moved in the reviews around it. Only looks.

- `app_id`, required: The game's Steam app id.

### `before_after`

Compares each subject's figures in a read game's reviews from the four weeks before one developer
update with the four weeks after. Get the update's id from game_updates. Use since_last_look for
what is new to the person instead. Only looks.

- `app_id`, required: The game's Steam app id.
- `gid`, required: The update's id, as `game_updates` gives it.
- `kind`: One kind of reviewer only, one of the kinds `reading` lists under `who`, or none for every
  reviewer.

### `compare`

Sets read games side by side and gives, for each, its reviews, the share recommending it and every
subject's counts. Use it for games you name, group_reading for a saved group, and who_wrote for
kinds of reviewer within one game. Only looks.

- `app_ids`, required: Steam app ids.

### `group_reading`

Adds up what players say across the read games of one saved group: each subject's share, praise and
complaint, and which games raise it most, with unread games listed. Take the name from groups, and
use compare for games not in a group. Only looks.

- `name`, required: The group's name, as `groups` gives it.

## Search by meaning

### `meaning_offer`

Says whether a read game is ready for search_by_meaning and what preparing it would take on this
machine: time, disk, download, and any job already doing it. It gives a time only once this machine
has timed a preparation. It starts nothing. To prepare it, call queue with a prepare task. Only
looks.

- `app_id`, required: The game's Steam app id.

### `choose_meaning`

Sets whether every game read from now on is also prepared for search by meaning.

- `every_game`, required: True to prepare every game read from now on.

### `search_by_meaning`

Finds up to 50 claims of a prepared game closest in meaning to the query, best first, leaving out
those search_game finds by its words. The game must be prepared first: queue a prepare task and wait
until work shows it done. This fails while another game is being prepared. Only looks.

- `app_id`, required: A prepared game's Steam app id.
- `query`, required: The meaning to find claims for.

### `writer_offer`

Says whether preparing a game also writes a paragraph of what stands out, and how much of the writer
model is still to download. choose_writer changes it. meaning_offer prices one game's preparation.
Only looks.

### `choose_writer`

Sets whether preparing a game for search by meaning also writes a paragraph of what stands out, with
a model on this machine.

- `write`, required: Whether preparing a game also writes its paragraph.

## Jobs

### `work`

Shows the jobs already queued: what each is, its state, progress and time left. It starts nothing,
which queue does. Without app_id it gives every running job and a few of each other state, counting
those left out. Only looks.

- `app_id`: Only the jobs about this game, every one of them.
- `jobs`: How many jobs of each other state: the next queued, the latest ended. The default is 10.

### `read_offer`

Says which reader this machine reads with, whether it is here and how much is left to download. On a
machine reading on the processor it also estimates a game's reading time for each reader size it has
timed here, and gives none for the others. reader_options compares the sizes themselves. Only looks.

- `app_id`: The game to price a read of. With none, no time is estimated.
- `language`: The Steam tag of the language to read, such as english or schinese, or none for every
  language.

### `queue`

Starts jobs: downloads, updates, reads, recounts, preparations for search by meaning, checks, model
downloads and exports. An export takes a full path, or with none the person is asked where to save
and the call waits. Returns the ids in order, one per game for an update of every game, with null
for an export the person cancelled. Follow them with work.

- `tasks`, required: The jobs to start. Jobs that share the network, the graphics card or the disk
  run one after another, in the order given.

### `stop_job`

Stops a job, or takes it off the board if it has not started.

- `id`, required: The job's id, from `queue` or `work`.

### `clear_finished`

Takes every done, failed and stopped job off the board. Their messages go, and open_report can no
longer open their reports. Queued and running jobs stay, as do games and saved files. Use it to tidy
the board once work has shown what you need.

### `open_report`

Opens a finished report job's page in the person's browser.

- `id`, required: The job's id, from `queue` or `work`.

## Settings and storage

### `settings`

Returns the app's settings, such as reader size, graphics card share, first-reading language and
checks, plus the library folder, the MCP clients on this computer and the HTTP server's address.
save_settings changes them. Only looks.

### `save_settings`

Replaces every setting at once, so give all of them.

- `search_every_game`, required: Whether every game read is prepared for search by meaning too.
- `settings`, required: Every setting, as `settings` gives them.

### `reader_options`

Lists the reader sizes, how accurate each is, what it needs and has left to download, whether it
runs on this machine, and the free room. read_offer is about reading one game. Only looks.

### `storage`

Measures what the library and the models take on disk, per game and per part, with the free room on
each drive. It removes nothing: free_room and remove_model do. Only looks.

### `free_room`

Deletes one part of a game's files, or the whole game, to free disk space. Without app_id it does so
for every game. Check storage first and ask the person. Reads and search preparations can be made
again and reviews downloaded again as Steam has them then, but removed earlier downloads cannot be
got back.

- `app_id`: The game to remove from, or none to remove that part from every game.
- `what`, required: What to remove.
  - `reads`: What the reader made of the newest download, so the game needs reading again.
  - `search`: What search by meaning needs, so the game needs preparing again.
  - `earlier`: Downloads older than the newest.
  - `partial`: Files left half written.
  - `game`: The whole game, also taken out of its groups.

### `remove_model`

Deletes one downloaded model, named by its key from storage, to free disk space. It refuses while a
job may need the model, a job that needs it later downloads it again, and removing the writer turns
paragraphs off.

- `key`, required: The model's key, as `storage` lists it.

## AI assistants

### `connect_client`

Adds this copy of the app to an MCP client's configuration and returns the settings. The client can
reach the open app from then on.

- `client`, required: The client's id, as `settings` lists it under `clients`.

### `disconnect_client`

Removes the steamgauge entry from one MCP client's configuration file, which settings names, and
returns the settings. Other entries stay. Restart the client so that it drops the server.
connect_client adds it back. Use it when the person no longer wants that assistant to reach the app.

- `client`, required: The client's id, as `settings` lists it under `clients`.

### `new_http_token`

Draws a new token for the HTTP server and returns the settings with it. Clients holding the old
token are shut out.

## Updates

### `about`

Tells this copy's version, how it was installed and checked, the newer release last heard of, the
version it was updated from, and who makes it and where. It asks nothing online: check_for_updates
asks GitHub, and whats_new lists the changes. Only looks.

### `check_for_updates`

Asks GitHub now for the newest SteamGauge release and returns what `about` returns.

### `whats_new`

Lists what changed in each release, from this version to a newer one, or else since the version this
copy was updated from, asking GitHub's releases API. It gives nothing where there is neither. about
gives the versions alone. Only looks.

### `saw_what_changed`

Records that the person has seen what changed in the last update, so the sidebar stops pointing at
it.

### `open_notices`

Opens the licences and notices of the open-source software SteamGauge is built on, in the system's
text viewer.

### `update_state`

Says where an update of SteamGauge stands (idle, downloading, verifying, installing or failed) and,
when idle, what keeps this copy from updating itself. Check it after update_now. about says whether
a newer release exists. Only looks.

### `update_now`

Updates SteamGauge to the newest release once its build provenance verifies, then restarts it. The
next call reaches the new version. While work someone started is queued or running it installs
nothing, and update_state says why.

### `show_update_file`

Opens the system's file manager at a verified update the app could not install, so the person can
install it by hand.

<!-- steamgauge-site: end -->
