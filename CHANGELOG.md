# Changelog

Every release, and what changed in it. Generated from the commit subjects,
which is why they are worth writing carefully.

## [2.18.0] - 2026-12-18

### Bug Fixes

- **agent-usage**: Show available credit and monthly additional usage separately (#699)

### Features

- **core**: Draw sparse canvases with Kitty pixels and a Braille fallback (#693)
- **agent-usage**: Show Vercel AI Gateway credits and Token Pass (#698)

### Tests

- Drive widget interactions on a headless terminal (#694)

## [2.17.0] - 2026-11-28

### Bug Fixes

- **agent-usage**: History follow-ups from OPS-303 - identity, lapsed grants, local turns (OPS-309) (#690)

### Documentation

- Position opscope as mission control for software factories (#680)
- **agents**: Record two working rules and ignore local tool state (#682)

### Features

- **agent-usage**: Utilisation history per provider and pool, with resets, overage and charts (OPS-303) (#681)

## [2.16.1] - 2026-11-27

### Bug Fixes

- **agent-usage**: Stop calling Antigravity's internal Google APIs (#685)

### Documentation

- **google-analytics**: Explain how GA4 grants decide which properties show (OPS-186) [skip-cr] (#679)

## [2.16.0] - 2026-11-18

### Bug Fixes

- **mux-activity**: Match a background agent's detail with / under Herdr and Luvus (OPS-281) (#629)
- **mux-activity**: Switch the Rex app to the pane focus selects (OPS-291) (#642)
- **github-actions**: Write the shared store only what actually changed (#662)
- **mux-activity**: Show Claude background agents under Luvus when agent list fails (#655)
- **core**: Restore terminal on every exit (#665)

### Features

- **mux-activity**: File Claude background agents under the session they belong to (OPS-292) (#647)
- **mux-activity**: Group agents and panes by state with g (OPS-293) (#649)
- **core**: Shared readings for fetches made of many requests (#646)
- **mux-activity**: Order states working first, then what needs a human (OPS-295) (#652)
- **github-actions**: Read GitHub's rate-limit reset and stamp readings with their own time (OPS-285 prep) (#645)
- **github-actions**: Share repo discovery and per-repo runs across panes, and stop at the rate limit (#659)
- **agent-usage**: Per-tab freshness, and every vendor's token guarded (#657)
- **github-prs**: Share the counts and the pooled pull-request list across panes (#660)
- **linear**: Share the workspace fetch across panes (#656)
- **github**: Share identity, calendar, board totals, day counts and landed timing across panes (#658)
- **core**: Add a discovery hook for settings pickers (#666)
- Share one coding agent catalogue across mux-activity and agent-activity (#669)

### Miscellaneous

- Initialize shared agent catalogue draft (OPS-300)
- Add a skill for measuring widget data usage in text and Kitty mode (OPS-201) (#667)

### Performance

- **github-actions**: Store only the run fields the board reads, and renew leases only when due (#664)
- **mux-activity**: Look up promoted agents' directories in one call (OPS-302) [skip-cr] (#672)

### Refactor

- **core**: Move the shared-readings store out of agent-usage into tc::readings (#639)
- **linear**: Split the workspace fetch from the per-pane board (OPS-286 prep) (#648)

### Tests

- **core**: Give the statefile lock test room on a slow runner (OPS-297) (#654)

## [2.15.0] - 2026-11-12

### CI

- Run Mac jobs on GitHub's standard hosted runners (#624)

### Features

- **mux-activity**: Fuzzy-search filter over agents and panes with / (OPS-277) (#620)
- **mux-activity**: Show Claude background agents and bind sessions by pid (#618)

## [2.14.0] - 2026-11-12

### CI

- Install rustup on a self-hosted Mac without editing shell profiles (OPS-278) (#623)

### Features

- **agent-activity**: Show local agents and their child work (#615)
- **agent-usage**: Share vendor readings across panes (OPS-274) (#619)

## [2.13.0] - 2026-11-11

### CI

- Run the macOS builds on the team's own Mac (OPS-272) (#609)

### Features

- **mux-activity**: Show work an agent left running under its row (#607)
- **mux-activity**: Show subagents from local session logs (#612)

## [2.12.0] - 2026-11-10

### Features

- **procs**: A process and services pane with CPU, memory and load (#597)

## [2.11.0] - 2026-11-09

### Bug Fixes

- **agent-usage**: Name a Claude Fable reset as one, and show unknown reset types as sent (OPS-269) (#602)

### Features

- **disk**: Who is writing, by service and by process, with what is waiting on disk (#593)

## [2.10.1] - 2026-11-09

### Bug Fixes

- **core**: A theme change recolours running widgets instead of restarting them (#599)

## [2.10.0] - 2026-11-07

### Documentation

- Allow transitions, a richer mouse and richer Kitty mode in the rules (#594)

### Features

- **mux-activity**: Space and rule workspace groups, drop the done tint (OPS-268) (#596)

## [2.9.2] - 2026-11-06

### Bug Fixes

- **disk**: Keep each name beside its figures on a wide pane (OPS-267) (#592)

## [2.9.1] - 2026-11-06

### Bug Fixes

- **clocks**: Stack the world clock's name and time on narrow panes (OPS-237) (#588)

## [2.9.0] - 2026-11-06

### Documentation

- **settings**: Break long field help into paragraphs and numbered steps (OPS-259) (#581)

### Features

- Themes - follow the terminal's colours, 51 built-in themes, your own theme files (OPS-260) (#582)

## [2.8.0] - 2026-11-06

### Features

- **mux-activity**: One widget for Rex, Herdr and Luvus, and widget aliases (OPS-252) (#575)

## [2.7.0] - 2026-11-05

### Bug Fixes

- **google-analytics**: Keep inside GA's daily quota all day, with several properties and panes (OPS-251) (#565)

### Features

- **google-search-console**: New widget for search performance, top terms and index health (OPS-187) (#448)

## [2.6.0] - 2026-11-04

### Features

- **clocks**: Show weather for one place and world-clock glyphs (OPS-78) (#546)
- **google-analytics**: New widget for GA4 realtime, baselines and key events (OPS-186) (#449)
- **clocks**: Report the pomodoro to Rex as a program status (#563)

## [2.5.0] - 2026-11-04

### Bug Fixes

- **disk**: One io chart, and stack mount points in narrow panes (#544)
- **disk**: Refresh the launcher preview and keep short mounts beside their figures (#545)
- **agent-usage**: Reread enabled agents after a settings save (#550)

### CI

- **release**: Mint the org GitHub App token in place of the PAT (#553)

### Documentation

- Link the opscope.stealth-factory.co product page (#555)

### Features

- **disk**: Show filesystem space and inodes (#527)
- **disk**: Show per-disk io and pressure (#530)
- **disk**: Project when a filesystem fills (#533)
- **disk**: Filesystem window in hours, 24 h by default; no [w] on disk detail (#552)
- **rex-panes**: Every Rex pane across every session, ordered by who needs you (#556)

## [2.4.0] - 2026-11-02

### Features

- **agent-usage**: Name claude max and ultra and show when ultra has no 5-hour limit (OPS-242) (#540)
- **core**: Own the notices channel for every binary (OPS-243) (#539)
- **core**: Count widget and launcher starts (OPS-127) (#536)

## [2.3.0] - 2026-10-27

### CI

- Publish main to npm as opscope@canary (#531)

### Documentation

- Explain GitHub Enterprise setup for the GitHub widgets (#532)

### Features

- **google-trends**: New widget showing Google's Trending Now feed (OPS-188) (#447)
- **core**: Persist 7- and 30-day notice dismissals and share a state-file writer (OPS-212) (#517)
- **google-trends**: Show regions as tabs (OPS-239) (#525)

## [2.2.0] - 2026-10-26

### Features

- **github**: Route github, github-actions, and github-prs to an Enterprise Cloud host (#521)

## [2.1.0] - 2026-10-26

### Bug Fixes

- **agent-usage**: Read Antigravity's Gemini weekly and 5h limits from `agy /usage` (OPS-198) (#514)

### Features

- **core**: A notices channel for warnings not tied to a row (OPS-195) (#460)

## [2.0.1] - 2026-10-26

### Bug Fixes

- **agent-usage**: Show Antigravity's Gemini quota after agy locked its local server (OPS-198)
- **agent-usage**: Read transcripts incrementally instead of whole on every refresh (OPS-207) (#482)
- **agent-usage**: Show Antigravity's Gemini quota after agy locked its local server (OPS-198) (#479)

### Documentation

- **agents**: Never push to main; every change goes through a PR

### Performance

- **agent-usage**: Read logs less, less often - windowed, gated, budgeted and persisted (OPS-208) (#485)
- **core**: Draw meters and bars as eighth-cell text (OPS-203) (#477)
- **core**: Draw loading placeholders as text, never an animated image (OPS-204) (#480)
- **core**: Upload only the changed part of line charts and heatmaps (OPS-205) (#484)

### Reverted

- Undo the OPS-198 commit pushed straight to main (#478)

## [2.0.0] - 2026-10-24

### Bug Fixes

- **core**: Draw text charts under herdr unless pixels are asked for (OPS-199) (#469)

### Features

- **core**: Add a Google service-account auth helper (OPS-185) (#446)
- **agent-usage**: Retire the CodeRabbit tab (OPS-200) (#468) — **breaking**

## [1.11.0] - 2026-10-23

### Features

- **agent-usage**: One set of steps for the Perplexity token, and an overview hint for pasted-token agents (OPS-183) (#439)
- **core**: Anchor tmux pixel charts with Unicode placeholders (OPS-157) (#366)

### Miscellaneous

- Add mattpocock/skills and cursor pstack skills (#457)

## [1.10.0] - 2026-10-22

### Bug Fixes

- **agent-usage**: Clarify the last-check status (#436)
- **agent-usage**: Show Claude's banked resets on its tab, as Codex does (OPS-190) (#452)

### Features

- **core**: Add Kitty notifications and large text for clocks and months (OPS-152) (#357)

### Performance

- **core**: Append chart samples with Kitty frame edits (OPS-155) (#364)

### Tests

- **agent-usage**: Read the Grok pool window at a fixed moment, not today (#450)

## [1.9.0] - 2026-10-15

### Bug Fixes

- **agent-usage**: Align Cursor metering with dashboard events (#433)

### Features

- **core**: Add underlined detail-view hyperlinks (OPS-150) (#359)

## [1.8.0] - 2026-10-14

### Bug Fixes

- **core**: Send Kitty images inline inside Herdr panes (OPS-171) (#412)
- **agent-usage**: Correct Sonnet 5.5 cache reads and OpenAI speed-tier rates (OPS-174) (#421)
- **latency**: Bound intervals and stop idle refresh animation (OPS-176) (#426)
- **core**: Quarantine first cell reply after child handoff (#425)

### CI

- Replace privileged PR trigger and narrow release permissions (#418)

### Documentation

- Document signed APT installation (#432)

### Features

- **core**: Rasterise charts at the reported cell size (OPS-149) (#360)
- **netwatch**: Move throughput labels onto chart borders (OPS-175)
- **netwatch**: Move throughput labels onto chart borders (OPS-175) (#423)
- **agent-usage**: Add a Perplexity tab for weekly limit, credits and billing (OPS-173) (#416)

### Miscellaneous

- Preserve latest main in netwatch restoration

### Reverted

- Restore main pending netwatch border-label review

## [1.7.0] - 2026-10-13

### Features

- **agent-usage**: Price gemini-4-argon on its own row (OPS-170) (#409)

## [1.6.0] - 2026-10-13

### Bug Fixes

- **agent-usage**: Order Antigravity windows by model (#410)

### Features

- **agent-usage**: Price gemini-4-argon on its own row (OPS-170)

### Reverted

- Feat(agent-usage): price gemini-4-argon on its own row (OPS-170) (#408)

## [1.5.1] - 2026-10-13

### Bug Fixes

- **refresh**: Preserve pending work and discovered scopes (#402)
- **apt**: Notify repository after every tagged release (#403)
- **vercel-deployments**: Clarify discovered team coverage (#405)
- **homebrew**: Preserve installed launcher checks in generated formula (#401)

## [1.5.0] - 2026-10-13

### Bug Fixes

- **agent-usage**: Say "reading usage" on first load, spinner after the text (OPS-169) (#399)
- **core**: Remove the replaced Kitty placement so old chart frames do not linger (OPS-168) (#397)

### Features

- **core**: Show refresh activity in widget titles (#390)

## [1.4.0] - 2026-10-13

### Features

- **packaging**: Ship Debian packages and signed APT integration (OPS-67) (#392)

## [1.3.0] - 2026-10-13

### Bug Fixes

- **agent-usage**: Compress reset timestamps (#384)
- **core**: Stop Kitty upload feedback loops for unchanged pixels (#391)
- **agent-usage**: Align Claude reset cache freshness (#394)

### Documentation

- Recommend npm as the default installation method (#380)
- Retire present-tense Python port narration (#385)

### Features

- **core**: Send local chart images through shared memory (OPS-154) (#362)
- **agent-usage**: Support Cursor and Grok's unified SpaceXSI plan beside their own plans (OPS-162)
- **agent-usage**: Support the unified SpaceXSI plan for Cursor and Grok (OPS-162) (#387)

### Performance

- **core**: Rasterise only the visible chart crop (OPS-148) (#358)

### Reverted

- Feat(agent-usage): support Cursor and Grok's unified SpaceXSI plan (OPS-162) (#386)

## [1.2.0] - 2026-10-13

### Features

- **core**: Styled underlines for stale, partial, and over-threshold values (OPS-151) (#356)
- Support Homebrew installation and release updates (#377)
- **core**: Turn on the kitty keyboard protocol to remove the Esc delay (OPS-153) (#361)

## [1.1.0] - 2026-10-12

### Bug Fixes

- **agent-usage**: Restore pace marker padding (OPS-159) (#372)

### Features

- **agent-usage**: Pace Devin's lanes and restore the bar gradient on Kitty (#370)

## [1.0.1] - 2026-10-11

### Bug Fixes

- **ci**: Pack only widget directories in the release tarball (#367)

## [1.0.0] - 2026-10-11

### Features

- **core**: Add Kitty graphics with automatic text fallback (#332)

## [0.40.0] - 2026-10-11

### CI

- Migrate GitHub Actions runtimes to Node 24 (#339)

### Features

- **agent-usage**: Detect Devin via the signed-in CLI's credentials (#354)
- **widgets**: Refresh Luvus and Herdr panes on session events (#340)

## [0.39.0] - 2026-10-10

### Features

- **agent-usage**: Show Claude account reset availability (#337)

## [0.38.1] - 2026-10-10

### Bug Fixes

- **agent-usage**: Meter Claude without its stats cache (#334)

## [0.38.0] - 2026-10-07

### Features

- **panes**: Hide opscope processes with a shared visibility toggle (#330)

## [0.37.3] - 2026-10-07

### Bug Fixes

- Let widget text columns grow with the pane (#328)

## [0.37.2] - 2026-10-06

### Bug Fixes

- **vercel**: List each deployment once when personal and team scopes overlap (#325)

## [0.37.1] - 2026-10-06

### Performance

- **core**: Rewrite only the rows that changed in tc::draw() (#319)

## [0.37.0] - 2026-10-06

### Features

- **agent-usage**: Count only work days in the pace (#322)

## [0.36.0] - 2026-10-01

### Features

- **agent-usage**: Price gpt-6.1-sol and bill Codex speed tiers (#317)

### Miscellaneous

- Retarget retired TOY team citations to OPS (#316)

## [0.35.1] - 2026-09-30

### Bug Fixes

- **agent-usage**: Keep the CodeRabbit summary compact (#310)
- **agent-usage**: Make r ask the quota endpoints again (#307)

## [0.35.0] - 2026-09-30

### Features

- **agent-usage**: Show CodeRabbit's fair-use headroom on [+] (#305)

## [0.34.0] - 2026-09-29

### Bug Fixes

- **agent-usage**: Send anthropic-beta oauth header on Claude OAuth requests (#301)

### Features

- **agent-usage**: Estimate CodeRabbit's fair-use rate from the week's reviews (#303)

## [0.33.0] - 2026-09-29

### Bug Fixes

- **agent-usage**: Hide tabs until auto-detect finishes (#298)
- **agent-usage**: Leave a blank line above the Codex reset summary (#297)

### Features

- **agent-usage**: Draw CodeRabbit's rolling allowance from CLI 0.8 (#299)

## [0.32.1] - 2026-09-29

### Bug Fixes

- **core**: Stop the terminal erasing the last column of every row (#294)

## [0.32.0] - 2026-09-29

### Bug Fixes

- **agent-usage**: Indent Codex banked resets in the summary (#290)

### Features

- **agent-usage**: Add Devin and Droid quotas (#288)
- **core**: Show the running version on every pane's top row (#291)

### Refactor

- **settings**: Read secret fields from the widget schema (#292)

## [0.31.0] - 2026-09-28

### Features

- **agent-usage**: Price claude-sonnet-5-5 on its own row (#286)

## [0.30.2] - 2026-09-28

### Bug Fixes

- **vercel-deployments**: Skip teams that require SAML SSO instead of erroring (#284)

## [0.30.1] - 2026-09-28

### Bug Fixes

- **github**: Keep the PR FLOW figures up through a refresh (#281)

## [0.30.0] - 2026-09-27

### Features

- **agent-usage**: Add a CodeRabbit tab from coderabbit usage (#274)
- **agent-usage**: Add a Notion AI tab read with a pasted token_v2 (#275)

## [0.29.1] - 2026-09-27

### Bug Fixes

- **herdr-panes**: Bring an agent's tab into view before focusing it (#276)

## [0.29.0] - 2026-09-25

### Features

- **agent-usage**: Lay out Codex reset credits under the title (#271)

## [0.28.0] - 2026-09-25

### Features

- **agent-usage**: Show Codex banked reset credits (#269)

## [0.27.0] - 2026-09-22

### Features

- **agent-usage**: Price gpt-6-sol, gpt-6-luna, and claude-opus-5-5 (#266)

## [0.26.0] - 2026-09-22

### Features

- **agent-usage**: Price grok-4.7 on its own row (#264)

### Refactor

- **settings**: A name is set on the entry's screen, not typed as punctuation (#262)

## [0.25.0] - 2026-09-21

### Features

- **github**: Rename RATE to HELD and add R24 T2D (#252)
- **github**: Say what HELD, R24 and T2D mean, behind [i] (#260)
- **github**: The legend sits above the table, and the footer names it (#261)

## [0.24.0] - 2026-09-20

### Features

- **core**: Retire the terminal.mouse option (#255) — **breaking**

## [0.23.0] - 2026-09-20

### Features

- **agent-usage**: Named Claude profiles, and a settings screen that can edit them (#251)

## [0.22.1] - 2026-09-17

### Bug Fixes

- **agent-usage**: Count the Claude stats lag in the calendar it is stated in (#248)

## [0.22.0] - 2026-09-16

### Features

- **agent-usage**: Draw Claude's extra usage the way Cursor's is drawn (#244)

## [0.21.0] - 2026-09-16

### Features

- **clocks**: One pomodoro across every pane, announced once (#241)

## [0.20.0] - 2026-09-15

### Features

- **agent-usage**: Metered rows carry their tokens, and unpriced models get rows (#237)

## [0.19.1] - 2026-09-14

### Bug Fixes

- **agent-usage**: Poll Grok inside the window that judges the reading (#232)
- **agent-usage**: Cap the Grok poll below the age that judges it (#235)

### CI

- Publish straight to latest again, and drop the promote job (#231)

## [0.19.0] - 2026-09-13

### Features

- **core**: A click is a key, so a footer becomes clickable in two lines (#225)
- **widgets**: Every widget answers a click (#229)

## [0.18.0] - 2026-09-13

### Features

- **launcher**: The version on the title row, and a pane that scrolls whole (#224)

## [0.17.0] - 2026-09-13

### Features

- **luvus**: The launcher on right-click, so the module has a way in (#221)

## [0.16.1] - 2026-09-13

### Bug Fixes

- **luvus**: The manifest at the repo root, so owner/repo installs (#216)

### CI

- Publish npm under `next` and move `latest` only once it installs (#219)

## [0.16.0] - 2026-09-13

### Bug Fixes

- **github**: Spend PR FLOW's width on the chart, not on wording (#210)
- **github-prs**: Colour each figure like the bars it stands beside (#214)

### Features

- **github**: Draw opened and merged in the last 24h beside PR FLOW (#208)
- **luvus**: The widgets as a Luvus module, with its panes generated (#206)

## [0.15.2] - 2026-09-13

### Bug Fixes

- **widgets**: Three toggles say what the next press does, and tailnet names its filter (#202)

## [0.15.1] - 2026-09-12

### Bug Fixes

- **widgets**: Hints name the next press, and the pane names its filters (#199)

### Documentation

- Take the plumbing out of the widget pages (#198)

## [0.15.0] - 2026-09-12

### Bug Fixes

- **github-prs**: Stop the search from timing out, and scroll the whole widget (#174)
- **github**: Say whose contributions the calendar counts (#178)
- **github**: Colour the merge rate the way round it is read (#186)
- **github-prs**: Count what was opened, and say whose age AGE is (#185)
- **core**: Lift the ramp's hot end where it lands on a tinted row (#192)

### Features

- **github-prs**: Draw merged-per-day beside opened, and the last 24 hours large (#168)
- **agent-usage**: Lanes on [+] for Cursor extra usage and Grok on-demand allowance (#169)
- **luvus-panes**: Read a Luvus session over UHP 1.0 (#183)
- **core**: Let a widget write a command's stdin (#191)
- **luvus-panes**: Draw resumable sessions, what is claimable, and the checkout (#190)
- **luvus-panes**: Say what a blocked agent is blocked on (#194)

### Miscellaneous

- **core**: Start OPS-101 — a stdin-capable run helper

### Performance

- **github-prs**: Put the two count requests in flight at once (#195)

### Tests

- Derive the widget count instead of restating it (#193)

## [0.14.0] - 2026-09-11

### Bug Fixes

- **agent-usage**: Renew Grok's token after it lapses, and keep the last live reading across the lapse (#162)

### Features

- **agent-usage**: Ask x.ai for Grok's quota by default (#160)

## [0.13.1] - 2026-09-09

### Bug Fixes

- **github-prs**: Keep the pane readable when GitHub search is slow (#157)

## [0.13.0] - 2026-09-05

### Features

- **agent-usage**: Price gpt-6-astra (#154)

## [0.12.0] - 2026-09-03

### Features

- **agent-usage**: Price gemini-3.8-flash (#152)

## [0.11.1] - 2026-09-02

### Bug Fixes

- **agent-usage**: Price claude-fable-5-1 on its own row (#150)

### Documentation

- Drop the Windows sentence from the platforms note

## [0.11.0] - 2026-09-01

### Features

- Add widget dependency declarations and doctor (#145)

## [0.10.0] - 2026-09-01

### CI

- Gate pull requests on macos (#143)

### Documentation

- **wiki**: Explain platform-specific widget code (#141)
- **wiki**: Complete widget contributor onboarding (#144)

### Features

- **ports**: Add macOS listener and traffic sources (#137)
- **link**: Add macOS TCP metrics (#139)

## [0.9.0] - 2026-08-31

### Features

- **netwatch**: Add macOS traffic monitoring (#132)
- **latency**: Add macOS ping support (#135)

## [0.8.1] - 2026-08-31

### Bug Fixes

- Point missing-config messages at the settings screen (#131)

## [0.8.0] - 2026-08-31

### Bug Fixes

- **vercel-deployments**: Scroll the complete list body (#127)
- **core**: Measure clipped text in terminal columns (#129)

### Features

- **ports**: Compile parsers on every target, acquire per OS (#115)

## [0.7.0] - 2026-08-31

### Features

- **months**: A month grid you can page through, with today in context (#98)

## [0.6.0] - 2026-08-31

### Bug Fixes

- **clocks**: Sort world-clock rows by this frame's offset (#113)

### Documentation

- Mark the Linux-only widgets, and a new compressed demo (#105)
- Say what is published, not what is not (#106)
- Drop the "Building the wall" section (#108)
- Npx is the official way, and it says so at the top (#109)

### Features

- Move settings into standalone widget packages (#76)

## [0.5.0] - 2026-08-28

### Bug Fixes

- **agent-usage**: Name Cursor lanes for what they show, not for its API fields (#93)

### Features

- The mouse wheel scrolls every widget, and the keys keep the selection (#95)

## [0.4.0] - 2026-08-28

### CI

- Open the release PR over REST so a repo-scoped token works (#85)

### Documentation

- Teach opscope <widget> instead of PATH-installing every binary (#86)

### Features

- Add github-actions, and standardise the three GitHub widgets (#78) — **breaking**

## [0.3.0] - 2026-08-27

### Bug Fixes

- Explain missing live quota per agent on the usage summary (#74)

### CI

- Open the release PR with GH_TOKEN when it is set (#83)

### Documentation

- Offer commercial licenses alongside AGPL (#81)

### Features

- Rename the usage widget to agent-usage (#75) — **breaking**

### Refactor

- **core**: Centralize shared widget helpers (#71)

## [0.2.2] - 2026-08-27

### Bug Fixes

- Publish packed dirs as local paths, not github shorthand (#68)

## [0.2.1] - 2026-08-27

### Bug Fixes

- Read packed package.json as a file, not a module (#66)

## [0.2.0] - 2026-08-27

### Features

- Rename the project, crates and launcher to opscope (#62) — **breaking**
- Ship the widgets through npm (#59)

## [0.1.3] - 2026-08-26

### Bug Fixes

- **ci**: Never cancel a run on main (#57)

### Documentation

- Record what the release automation cost to get right (#55)
- Make the download instructions actually lead somewhere (#56)

## [0.1.2] - 2026-08-26

### Bug Fixes

- **ci**: Do not offer a release for documentation alone (#53)

### Documentation

- Say that prebuilt binaries exist, and how a release is cut (#51)

## [0.1.1] - 2026-08-26

### Bug Fixes

- **ci**: Fetch git-cliff directly instead of through an installer action (#45)
- **ci**: Tidy what the release PR writes (#47)
- Ignore config backups, which the existing rules did not cover (#49)
- **ci**: Put the blank line back between the release notes and the rule (#50)

### CI

- Build and test every pull request (#48)

## [0.1.0] - 2026-08-26

The first tagged release, and the baseline the version numbers count from.

Everything before this point is the project finding its shape: ten fabricated
panels, then the slow replacement of each one with something wired to a real
source, then a port of the lot from Python to Rust. Roughly two hundred commits
of that, written before there was a changelog to write them for, and summarising
them line by line here would say less than this paragraph does.

What the release contains:

- **Fourteen widgets**, one binary each: `clocks`, `deployments`, `github`,
  `herdr-panes`, `latency`, `linear`, `link`, `matrix`, `netwatch`, `ports`,
  `pr`, `start`, `tailnet` and `usage`.
- **Self-contained binaries.** SQLite is compiled in; nothing is linked beyond
  the platform's own C runtime, and the build fails if that stops being true.
- **Three targets**: `x86_64-unknown-linux-gnu` (built against glibc 2.35),
  `aarch64-apple-darwin` and `x86_64-apple-darwin`.
- **Every number on screen is real.** `matrix` is the one deliberate exception
  and computes nothing on purpose.

From here the version is computed from conventional commit subjects, and this
file is written by the release machinery rather than by hand.
