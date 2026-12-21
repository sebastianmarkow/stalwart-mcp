# Security policy

## Supported versions

Only the latest release gets security fixes. Before you report, check that the
problem is still there in it.

## Reporting a vulnerability

Please report a vulnerability in private, not in a public issue: use GitHub's
private vulnerability reporting for this repository. On the repository page,
open **Security**, then **Report a vulnerability**
(<https://github.com/sebastianmarkow/stalwart-mcp/security/advisories/new>).

Say what you found, which version or commit it is in, and how to reproduce it.
A configuration with example values helps; never send real keys, passwords or
mail.

You get an answer in the advisory. When a fix is ready it is released, and the
advisory is published with credit to you unless you ask otherwise.

## What counts

The server stands between an agent and one Stalwart account, so the things
that matter most are ways around what it promises in the README's
[security model](README.md#security-model): a key doing more than its levels
allow, a change that gets past a guard (etags, attendees, series, the check
that nothing else in an item changes), mail sent without passing the
allowlist, the validator, the cap or the confirmation, content or secrets in
the log, and a result or a request that gets past a size limit.

An instruction hidden in a message that an agent follows is a limit of the
approach, which the README describes under
[Using it safely](README.md#using-it-safely). It is a vulnerability here when
the server could have kept its own promise and did not: hidden text that
reaches a result, or a missing content warning.
