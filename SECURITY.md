# Security policy

## Supported versions

Only the latest release of Ferrolattice receives security fixes. Please update
before reporting a problem, and check whether it still happens on `main`.

## Reporting a vulnerability

Please **do not open a public issue** for security problems.

Report them privately through GitHub's security advisories: open the
repository's **Security** tab and click **Report a vulnerability**. Only the
maintainers can see the report, and we can work on a fix and an advisory
together with you there.

Helpful details:

- the Ferrolattice version (or commit) and your operating system,
- what an attacker can do and what they need for it (a malicious homeserver,
  a message from another user, local access, ...),
- steps to reproduce, ideally with a test account or the mock backend
  (`cargo run -p ferrolattice-app --features ferrolattice-core/mock`).

Please do not include real chat contents, access tokens, recovery keys or
other personal data in the report.

We aim to acknowledge a report within a week and to publish a fix and an
advisory as soon as one is ready. We are happy to credit you unless you
prefer to stay anonymous.

## Scope

In scope: the Ferrolattice application and its crates in this repository,
for example leaks of message contents or keys (logs, files, other local
users), unsafe handling of received messages, files or links, weaknesses in
how the session and its secrets are stored, and bypasses of the end-to-end
encryption trust warnings.

Problems in dependencies such as the Matrix Rust SDK or Slint should be
reported to those projects; tell us too if Ferrolattice is affected.

## How Ferrolattice protects your data

- Access tokens and the passphrase of the local database live in the
  operating system's keyring (Secret Service on Linux, Credential Manager on
  Windows), never in plain files. Without a keyring the app refuses to sign
  in instead of storing secrets unprotected.
- The local Matrix database is encrypted with a random 256-bit passphrase.
- Data and cache folders are private to your user account (mode 0700 on
  Linux). The cache holds decrypted media; signing out deletes it together
  with the database, the keyring entry and the avatar cache.
- Logs never contain message texts, passwords, tokens, recovery keys or QR
  codes.
- Link previews are fetched through your homeserver, never directly from the
  linked site, and are off in encrypted chats unless you turn them on.
- Received files that could run programs (for example `.exe`, `.msi`,
  `.desktop`, scripts) are never opened with one click; Ferrolattice shows
  them in your file manager instead.
