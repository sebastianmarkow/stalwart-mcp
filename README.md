# stalwart-mcp

[![CI](https://github.com/sebastianmarkow/stalwart-mcp/actions/workflows/ci.yml/badge.svg)](https://github.com/sebastianmarkow/stalwart-mcp/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/sebastianmarkow/stalwart-mcp)](https://github.com/sebastianmarkow/stalwart-mcp/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

An [MCP](https://modelcontextprotocol.io) server that gives AI agents access
to your calendars, tasks, contacts and mail on a self-hosted
[Stalwart](https://stalw.art) server. It works with claude.ai custom
connectors, Claude Code and other MCP clients.

Calendars and tasks are reached over CalDAV, contacts over CardDAV and mail
over JMAP. Each client gets its own API key with its own permissions, and the
server enforces them.

## Features

- **Calendars and tasks:** list, read, create, change and delete events and
  tasks; recurring events are expanded; time zones are handled.
- **Contacts:** search, read, create, change and delete contacts.
- **Mail:** search, read messages and threads, write drafts, mark, flag, move
  and trash mail, and send drafts.
- **Per-key permissions:** separate `none` / `read` / `write` levels for the
  calendar, for tasks and for contacts, and `none` / `read` / `write` / `send`
  for mail.
- **Safe changes:** every update needs the item's etag, edits touch only the
  lines they change, invitations are never modified, and a recurring series
  is only changed when the agent says so.
- **Guarded sending:** a recipient allowlist, a daily cap, a strict draft
  validator, and a confirmation form for the person where the client
  supports it.
- **Built for agents:** short list results, full single-item results, short
  readable ids, server-side filtering, and errors that say what to do next.
- **Content-free logs**, with an optional JSON format.

Tested with Stalwart 1.3.1 and 1.3.2.

## Quick start

You need a Stalwart account for the agents and a public host name with TLS.

1. **Create a Stalwart app password** for that account, limited to the
   permissions the server needs. See
   [Stalwart permissions](docs/security.md#stalwart-permissions) for the list
   and a ready-made request.

2. **Write a configuration.** Copy [`examples/config.toml`](examples/config.toml),
   set the Stalwart URL and account, `default_timezone` and `allowed_hosts`,
   and put the app password in a file next to it.

3. **Create a key for each client:**

   ```sh
   docker run --rm ghcr.io/sebastianmarkow/stalwart-mcp:0.5 \
     keygen --name claude-ai --calendar write --tasks write --mail read
   ```

   `keygen` prints the key once, and the `[[keys]]` entry to paste into the
   configuration. Only a hash of the key is stored.

4. **Run the server:**

   ```sh
   docker run -d --name stalwart-mcp --restart unless-stopped \
     -p 127.0.0.1:8080:8080 \
     -v ./config.toml:/etc/stalwart-mcp/config.toml:ro \
     -v ./stalwart-app-password:/etc/stalwart-mcp/stalwart-app-password:ro \
     ghcr.io/sebastianmarkow/stalwart-mcp:0.5
   ```

   Inside the container, set `listen = "0.0.0.0:8080"`. The image is built for
   `linux/amd64` and runs as user 10001, which must be able to read the
   mounted files.

5. **Put a TLS reverse proxy in front.** For example, with Caddy:

   ```
   mcp.example.com {
       reverse_proxy 127.0.0.1:8080
   }
   ```

   `GET /healthz` answers `ok` without a key.

To build from source instead: `cargo build --release` (Rust 1.89 or newer).

## Connecting a client

**claude.ai:** add a custom connector with the URL
`https://mcp.example.com/mcp`. Choose the **API key** sign-in and send the key
as `Authorization`, or choose **No sign-in** and add the key under **Request
headers** (`authorization`, `x-api-key` or `x-auth-token`). The server accepts
the bare key or `Bearer <key>`.

**Claude Code:**

```sh
claude mcp add --transport http stalwart https://mcp.example.com/mcp \
  --header "Authorization: Bearer $STALWART_MCP_KEY"
```

In every client, set the tools that change data, and `send_draft` above all,
to ask before each use.

## Configuration

All options are described in [`examples/config.toml`](examples/config.toml).
The main ones:

| Setting | Purpose |
| --- | --- |
| `[stalwart]` `url`, `username`, `password_file` | The Stalwart account and its app password |
| `default_timezone` | Time zone for times given without one |
| `allowed_hosts`, `allowed_origins` | Host names and browser origins the server accepts |
| `[[keys]]` | One entry per client: name, key hash and levels |
| `[mail]` `send_allowed_recipients` | Who mail may be sent to; without it nothing is sent |
| `[mail]` `send_limit_per_day` | Sends per day, all keys together (default 20) |
| `limits` | Writes and deletes per key and day (defaults 300 and 50) |
| `log_format` | `text` (default) or `json` |

### Key levels

| Level | Tools |
| --- | --- |
| calendar `read` | `list_events`, and `list_collections`, `get_item` for events |
| calendar `write` | adds `create_event`, `update_event`, and `delete_item` for events |
| tasks `read` | `list_tasks`, and `list_collections`, `get_item` for tasks |
| tasks `write` | adds `create_task`, `update_task`, and `delete_item` for tasks |
| contacts `read` | `search_contacts`, `get_contact` |
| contacts `write` | adds `create_contact`, `update_contact`, `delete_contact` |
| mail `read` | `list_mailboxes`, `search_emails`, `get_email`, `get_thread` |
| mail `write` | adds `create_draft`, `delete_draft`, `organize_email` |
| mail `send` | adds `send_draft` |

The calendar, tasks and contacts levels are independent: a key with only
`tasks = "write"` never sees an event. The mail levels build on each other.

## Security

Tool results contain text written by other people, such as mail and
invitations, and no filter reliably stops an instruction hidden in it. What
protects you is what each key is allowed to do:

- Give each client the lowest levels it needs.
- Keep `send_allowed_recipients` short, and avoid `"*"`.
- Keep the tools that change data on "ask before each use".
- Don't give an agent that reads mail web browsing or fetch tools in the same
  conversation.

The server never uses your account password, and the app password it uses
can't change account settings or create credentials. Deletes are permanent.
Before a mail is sent, clients that support MCP forms show the person a
confirmation.

Details are in [docs/security.md](docs/security.md). To report a
vulnerability, see [SECURITY.md](SECURITY.md).

## Limitations

- One Stalwart account per server.
- A single occurrence of a recurring event can't be edited on its own.
- Events with attendees are read-only.
- Contact groups, photos and address books can't be changed, nor can a
  contact's middle name, prefix, suffix, nickname or links. New contacts go to
  the default address book.
- A search reads at most 2,000 contacts of an address book (Stalwart's
  `maxResults`), and says so when there are more.
- Mail is plain text: HTML is converted to text, and drafts have no
  attachments.
- A draft can't be edited: delete it and write a new one.
- Each call changes one item. There are no batch writes, so one approval
  never covers several changes, deletions or sends.
- Unattended runs (for example `claude -p`) can't send mail, because nobody
  can answer the confirmation form.
- Apple Reminders on a CalDAV account has no subtasks, tags or smart lists;
  Apple offers those only for iCloud.

## Documentation

- [Security model](docs/security.md): permissions, guards, sending rules and
  the confirmation form
- [Operations](docs/operations.md): logs, key and password rotation, image
  verification
- [Results](docs/results.md): what the tools return
- [Design](docs/design.md): why it works the way it does, and what was left out
- [Stalwart notes](docs/stalwart-notes.md): the Stalwart behaviour the server
  relies on
- [Changelog](CHANGELOG.md)

## Development

```sh
cargo test     # needs Docker; starts Stalwart containers for the integration tests
STALWART_IMAGE=stalwartlabs/stalwart:v1.3.1 cargo test   # against another Stalwart version
```

An evaluation suite drives the server with Claude Code against a test
Stalwart: `cargo test --test evals -- --ignored` (needs a logged-in `claude`).
`cargo test --test multi_agent -- --nocapture` runs four keys against one
server at the same time and prints the latencies it saw.

Releases are made by pushing a `vX.Y.Z` tag that matches the version in
`Cargo.toml`. CI builds the image, publishes it to `ghcr.io` with a build
provenance attestation, and creates the GitHub release.

## License

MIT, see [LICENSE](LICENSE). The Unicode data tables are under the Unicode
License, see [LICENSE-UNICODE](LICENSE-UNICODE).
