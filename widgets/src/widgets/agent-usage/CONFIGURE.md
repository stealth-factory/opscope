# Configure `agent-usage`

This is configuration guidance for people and AI assistants. It is documentation, not an executable skill and not permission to change files or external services.

## Real source

Local state left by installed coding agents, plus only the optional remote quota calls described in the README.

## Settings owned here

The owned section is `agent_usage`. A legacy `usage` section is used only when `agent_usage` is absent.

Declared fields: `auto_detect_agent`, `agents`, `exclude_agents`, `refresh`, `work_days_per_week`, `rates`, `plan_cost`, `antigravity_start`, `grok_ping`, `grok_ping_minutes`, `history_watch_gap`, `history_near_zero`, `history_offline_fall`, `history_offline_fall_pct`, `history_reset_effect`, `share_readings`, `claude_config_dirs`, `notion_token`, `notion_token_env`, `notion_workspace`, `perplexity_token`, `perplexity_token_env`, `devin_token`, `devin_token_env`, `devin_org`, `devin_cli_credentials`, `factory_api_key`, `factory_api_key_env`, `vercel_api_key`, `vercel_api_key_env`, `vercel_usage_team`

The field types, defaults, order, and inline help come from `settings.json` in this folder. Use the widget's settings screen (press `,`) instead of constructing JSON by hand.

`rates` is the rate card the widget ships, not a JSON field. `↵` on it opens one screen listing models — the ones already set, or the whole card when none are; `tab` switches, typing searches all of them. `↵` on a model opens its priced kinds with the published price as each default, and `esc` returns to the card with the search intact. Opening a model writes nothing; an entry appears when a number is set, and `[d]efault` removes it whole. **Set only the kinds that are actually wrong.** Config wins per kind, so an untouched kind keeps tracking the shipped card and still receives the vendor's next correction; writing all five pins that model to today's prices for good. Never copy the published numbers in to "make them explicit" — that is the stale-price failure, arranged by hand.

## Safe configuration process

1. Inspect which supported agents are installed or have local state. Do not read or print their credential contents.
2. Read the resolved path shown by the settings screen and the current values before proposing changes.
3. Ask before fixing the agent list, naming extra Claude config dirs, setting personal plan costs/rates, turning `grok_ping` off, or changing whether another CLI may be started. Extra Claude directories are a list on `claude_config_dirs`; unset or empty keeps the single `~/.claude` tab. An entry is either a path or `{"path": "…", "label": "…"}`, where the label is what the tab and the `[+]` group read; absent, empty or whitespace falls back to the directory's own name. The default `~/.claude` is the exception: a label on it is inert and it always reads `CLAUDE`. With one directory, the label is unused and both read `CLAUDE`. **The settings screen writes both.** `↵` on a row, or on an empty box, opens path and label as named fields — propose the change there rather than a hand edit to `config.json`.
4. `notion_token` is a Notion session cookie, a full sign-in to the user's account. Never read it from a browser, the Notion app or their cookie stores; the user copies it themselves and pastes it into the settings screen, or sets the environment variable `notion_token_env` names. Keep `config.json` chmod 600. `notion_workspace` is a workspace id and is needed only when the first Business or Enterprise workspace is not the one wanted. `perplexity_token` is a Perplexity session cookie on the same terms: the user copies `__Secure-next-auth.session-token` from perplexity.ai themselves, or sets the variable `perplexity_token_env` names (`PERPLEXITY_SESSION_TOKEN`). Never read it from a browser or its cookie stores.
5. `devin_token` is a Devin bearer token and `devin_org` is the organization it is read for. Never import either from a browser. The user pastes the token, or sets the variable `devin_token_env` names (`DEVIN_AUTHORIZATION` is an alias of that variable, not a second field). Both are required before Devin is discovered - or found in the signed-in Devin CLI's own files (`credentials.toml`'s `windsurf_api_key`, `config.json`'s `devin.org_id`) while `devin_cli_credentials` is on, which it is by default; that is file data the CLI wrote for tools, not a browser import. `factory_api_key` is a Factory API key for Droid. Empty falls through to `factory_api_key_env` and then to `FACTORY_API_KEY` in `~/.factory/.env`. Do not print any of these values.
6. For Vercel AI Gateway, use a key from the intended team's AI Gateway → API Keys screen. Prefer `AI_GATEWAY_API_KEY` or the variable named by `vercel_api_key_env`. The masked `vercel_api_key` setting takes precedence. Never import a Vercel deployment token or print the key. Verify the team balance and any separate Token Pass on the `vercel` tab.
   For optional billing-cycle totals and model shares, set `vercel_usage_team` to the same team's slug or ID only when CLI reads are wanted. The installed Vercel CLI must be signed in with billing and AI Gateway log access. Confirm the displayed team matches the Gateway key. Empty disables CLI reads.
7. Change only this widget's declared section. Keep secrets out of chat, logs, shell history, source files, and screenshots.
8. Save through the settings screen and leave it — the widget rereads which agents are enabled on the way out, so no restart is needed. A refresh does the same when the saved settings changed. If that reread fails, the previous agents stay and the pane says why. Then verify that the real source answers, or that the pane gives a specific reason why it cannot.

## Boundaries

Do not fabricate hostnames, account names, team names, repositories, prices, ports, credentials, or successful readings. If a value cannot be established from the local environment or the user's explicit instruction, ask.
