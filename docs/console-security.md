# Console security and sensitive jobs

**Design only. None of this is built.** See [current logins](06-access-control.md#64-logins-on-the-http-api-and-the-console), [backups](11-backup.md) and [upgrades](13-setup.md#4a-upgrading-nadb-upgrade).

## 1. A second factor at login

Start with authenticator codes. Add FIDO2 as an option. Require HTTPS and a cluster with accounts and a key. Keep enrolment, login and approval on one configured origin. Issue a console token only after checking the password and registered factor.

**Authenticator app (TOTP).** Allow the node's own certificate and an IP address once the user accepts the browser warning. No private CA is required. Recommend trusted HTTPS. Without verifying the certificate, someone on the network can impersonate the node and relay both password and code in real time. They could also see the setup secret during enrolment. Compare the certificate fingerprint with the one on the machine through a separate trusted channel, especially if it changes.

Show the setup secret once and confirm a code. Accept the current 30-second step or either neighbour. Atomically record the highest accepted step per factor across all nodes, including enrolment and approvals. Reject it and earlier steps. If clocks drift, correct them or use another factor. Refuse codes on an unsynchronised server. See [RFC 6238](https://www.rfc-editor.org/rfc/rfc6238#section-5) and [NIST on one-time passwords](https://pages.nist.gov/800-63-4/sp800-63b.html#sec3).

**FIDO2 key or passkey.** Require browser-trusted HTTPS and a stable DNS name across failover. An IP literal cannot serve as the relying party ID. Use the name as that ID. Check the exact origin including port, challenge, signature, user presence and verification. Use maintained libraries. See [WebAuthn](https://www.w3.org/TR/webauthn-3/#rp-id).

Replicate policy, public keys, credential IDs, encrypted TOTP secrets, salted recovery-code hashes and counters outside SQL access. Only the verifier may decrypt secrets. Keep its wrapping key separate from cluster keys and backups. A compromised verifier could still read secrets. Passkey private keys stay with authenticators.

Have the Peacekeeper reserve each attempt against shared account and source limits, including recovery and approvals. After five failures in five minutes delay retries progressively. Commit single use before granting access. Refuse without quorum or current policy. Revoke sessions on policy changes.

**Lost phone.** Offer a spare factor and printable recovery codes at setup. A password and one unused recovery code allow replacement only. Without either fallback, one operator runs the proposed `nadb account reset-factor <account>` locally as root on a node. Root already controls that machine. Revoke old factors, recovery codes, sessions and approvals cluster-wide. Keep the factor requirement. Give root a single-use, short-lived enrolment invitation. Log the account, node, time and operator identity where available. Show the reset on the console and notify the account owner. Never log secrets. After restoring old state, invalidate sessions, approvals and recovery codes and require re-enrolment.

**Policy.** An administrator with fresh approval can require a factor per account or cluster, including future accounts. Verify identity separately before issuing enrolment invitations. Require all nodes to enforce policy before enabling it.

**MySQL still accepts the password alone.** All SQL grants remain usable. Restrict network access, separate accounts and protect HTTP Basic monitoring separately. Keep job rights outside SQL and bind them to account identities. Require factors cluster-wide to cover new logins created by SQL administrators.

## 2. Approving one action

Show the exact job and consequences. Require a fresh factor even in an open session, including for remote factor and privilege changes. Bind a random challenge to the account, session, cluster, action, target and immutable parameters. Expire it after 60 seconds. Verify a new assertion or unused code. Recheck rights and state, then consume the challenge and queue one job in a single replicated transaction. Reject edits and repeats. On uncertain completion look up the job ID. Record decisions and outcomes off-node. A code alone cannot prove what the user saw.

### Smallest safe first versions

Each needs its own permission and the one-action approval above.

- **Upgrade** one node to one signed release after local operator approval. A local helper, off by default, verifies the signature with a pinned key and checks the platform, version and file digest. Fix the service locally. Reject arbitrary commands, paths, URLs and downgrades. Lock upgrades cluster-wide and repeat order, health, space and rollback checks.
- **Back up** to one fixed destination. Encrypt, verify and retain independent immutable copies. Use separate restore credentials, test restores and allow no browser download.
- **Load** one size-limited dump into an isolated empty database. Bind approval to file digest and target. Restrict grants, enforce quotas and refuse administrative statements. Verify counts and checksums. Leave publication to a separate manual decision.

| Job | Stolen password | Stolen open browser | One compromised node |
|---|---|---|---|
| Upgrade | Can disrupt SQL within grants. Cannot approve an upgrade. | Can request approval. Cannot authorise a restart alone. | Can fake readiness or control its own helper. Keep other helpers and signing keys independent. |
| Backup | May read permitted SQL data. Cannot request an archive. | Can see permitted history. Cannot start or redirect a backup alone. | Can leak data or supply bad rows. Protect earlier copies independently. |
| Load | May still write through SQL. Cannot approve a load. | Can stage a file within limits. Cannot approve or swap the reviewed file. | Can change local data or reports. Verify independently before publication. |

The browser column assumes the thief cannot use the authenticator. A hostile node can serve a false page, capture sessions and misuse the shared cluster key. Treat the cluster as compromised. Isolate it, rotate credentials and verify from an independent machine.
