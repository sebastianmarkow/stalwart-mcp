# Results

Tool results are JSON, shaped to cost an agent few tokens. This page describes
the conventions; each tool's own description says what it takes.

## Conventions

- **Absent means unset.** A result has no null or empty fields. Flags and
  counts are always present, and a list tool's list is present even when
  empty.
- **Completeness.** `truncated` says whether a result was cut, and lists also
  carry `total`. Results stay under about 100,000 characters.
- **Lists are short, single items are full.** A list row has what it takes to
  choose an item, including the `id` and the `etag` a change needs.
  `get_item`, `get_contact` and `get_email` return the whole item. A row of
  `search_contacts` has no `etag`: a contact is read before it is changed.
- **Untrusted text.** Results that carry other people's text start with
  `content_warning`.
- **Ids.** A calendar or task list is named by its path segment (`default`),
  an event or task by `<collection>/<name>`: the name it is stored under,
  without `.ics` (`default/dentist`). A name of another form is written
  whole after a `~` (`default/~dentist.vcs`). Items this server creates get
  twelve random letters and digits (`default/Kq3ZxP0aB7tY`). A contact is
  named the same way, without `.vcf`. Mail ids are Stalwart's own. A mailbox is
  named by its role (`inbox`, `archive`, `sent`, `drafts`, `trash`, `junk`) or,
  without one, by its id; the six words always mean the role. Ids are for
  passing back, not for building: take them from a result. A character
  Stalwart encodes in a name (a space, `%`, anything outside ASCII) stays
  encoded in the id (`default/caf%C3%A9`), and no other spelling of an id is
  accepted.

## Events

`list_events` returns one row per occurrence, in time order. An event listed
once has all its fields in its row. An event listed several times has `id`,
`start`, `end` and `summary` in each row, and its other fields once under
`items`. A location, status or description appears in `items` only when all
listed occurrences share it; otherwise each row carries its own.

```json
{"content_warning": "...", "time_zone": "Europe/Berlin",
 "events": [
   {"id": "default/standup", "start": "2027-03-01T09:00:00+01:00", "end": "2027-03-01T09:15:00+01:00", "summary": "Standup"},
   {"id": "default/dentist", "start": "2027-03-02T10:00:00+01:00", "end": "2027-03-02T11:00:00+01:00", "summary": "Dentist",
    "collection_id": "default", "etag": "\"41\"", "location": "Main Street 1", "has_attendees": false},
   {"id": "default/standup", "start": "2027-03-08T09:00:00+01:00", "end": "2027-03-08T09:15:00+01:00", "summary": "Standup"}],
 "items": {"default/standup": {"collection_id": "default", "etag": "\"17\"", "recurrence_rule": "FREQ=WEEKLY;BYDAY=MO", "recurring": true, "has_attendees": false}},
 "total": 3, "truncated": false}
```

Ranges, all-day and floating times are read in `default_timezone`, which
`list_events` and `list_tasks` name once, as `time_zone` at the top. A row of
`list_events` has a `time_zone` of its own only when its zone is another;
`start` and `end` carry their offsets either way. A row of `list_tasks` has
none.
`create_event` and `update_event` take a `time_zone` for the event itself.

## Tasks

`list_tasks` takes `due_after` (inclusive) and `due_before` (exclusive):
Monday to the next Monday is "due this week". A task due on a date is due
until that day ends.

A due or start time given without an offset is read in `default_timezone`,
also for a task that is stored in another zone; the task keeps the zone it is
stored in.

## Changes

Creating or changing an event or task returns its `id`, the new `etag` and its
core fields as stored. A create also names, in `set`, every field of the tool
that the new item has: those the call gave and those left to a default, by
name and without their values. A field the call gave that is missing from
`set` was not stored (an empty text, or the zone of an all-day event).

```json
{"content_warning": "...", "id": "default/Kq3ZxP0aB7tY", "etag": "\"7\"", "summary": "Dentist",
 "start": "2027-03-02T10:00:00+01:00", "end": "2027-03-02T11:00:00+01:00",
 "time_zone": "Europe/Berlin", "set": ["summary", "start", "end", "time_zone", "location", "alarms"]}
```

A change lists the fields that `changed`:

```json
{"content_warning": "...", "id": "default/dentist", "etag": "\"42\"", "summary": "Dentist",
 "start": "2027-03-02T11:00:00+01:00", "end": "2027-03-02T12:00:00+01:00",
 "time_zone": "Europe/Berlin", "changed": ["start", "end"]}
```

When changing an item, a field left out or null stays as it is; an empty
string removes a text field, `alarms: []` removes the alarms and `priority: 0`
the priority. A new time for an event gives `start` and `end` together.

`delete_item` says what it removed (kind, summary, start or due date).
`create_draft` returns the draft's id, sender, recipients and subject, and
`organize_email` its id and what `changed`.

Calling a create tool twice makes two items. After an error, look before
calling again.

## Contacts

`search_contacts` lists contacts in the order of their names, with up to five
email addresses and phone numbers each. `get_contact`, `create_contact` and
`update_contact` return the contact in full:

```json
{"content_warning": "...", "id": "default/Kq3ZxP0aB7tY", "etag": "\"2464921665\"",
 "name": "Ada Lovelace", "given_name": "Ada", "surname": "Lovelace", "organization": "Engines Ltd",
 "email_addresses": [{"address": "ada@example.org", "label": "home"}],
 "phones": [{"number": "+49 170 1234567", "label": "work mobile"}],
 "birthday": "--12-10", "other_fields": ["photo"]}
```

`name` is what the contact is called: its name, or else its organization,
nickname or address. `prefix`, `middle_name`, `suffix`, `nicknames` and
`links` are shown and can't be set. A birthday without a year is `--MM-DD`, and
one stored as text is shown as it is. `other_fields` names what the contact also
holds and the result does not show. Fields are cut at 150 characters, the note
at 7,000 (`note_truncated`), and lists at 20 entries.

`email_addresses`, `phones` and `addresses` replace the whole list. An entry
given as it was read keeps everything stored with it, and its label also when
that is left out; a corrected number or address is a new entry. A list of more
than 20 entries can't be changed (`refused`, `too_many_entries`), and a `note`
that was truncated can only be removed (`note_too_long`). A group has
`kind: "group"` and is not changed or deleted (`contact_group`).

A new `given_name` or `surname` changes `name` with it where `name` holds the
old one. A name written out in another way (`ADA LOVELACE`, a nickname) stays,
and the result shows it.

`incomplete: true` in a search says that it did not reach every contact:
Stalwart returned only part of them, or one is stored under a name that makes
no id. Another page does not help then, unlike with `truncated`.

## Mail

`search_emails` returns short previews, or none with `preview: false`;
`get_email` returns a message whole, as plain text. A row's `mailboxes` says
where the message is: the role of the mailbox, or for one without a role its
id, whose name stands once in `mailbox_names` above the rows (where very many
do not fit there, `list_mailboxes` has the rest). Both can be given
back as `mailbox`. A search covers the trash and leaves out Junk. A row has
`reply_to` only when it names other addresses than `from`; `get_email` and
`get_thread` show it whenever the message has one.

`received_at` is a local time with its offset in `default_timezone`, which each
of the three reading tools names once, as `time_zone` at the top. `sent_at` is
what the message's own `Date` header says, in the sender's offset.

In `get_thread`, history that a later message quotes at its end is left out
when the quoted lines appear in an earlier message of the same result; the
message then carries `quoted_trimmed`. Any other quoted text stays.

## Errors

Every error has one of six codes:

| Code | Meaning |
| --- | --- |
| `invalid_argument` | the input is malformed or out of range |
| `not_found` | no such item, or none the key may see, in the same words; the message names the argument and where to get an id for it |
| `conflict` | the item changed since it was read (stale etag) |
| `not_permitted` | the key lacks the level; the message names it |
| `refused` | the server won't do it; `reason` says why, for example `recurring_series` or `not_confirmed` |
| `upstream_error` | Stalwart couldn't be reached, rejected the app password, or refused the change |

