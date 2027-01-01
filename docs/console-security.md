# Console security and sensitive jobs

**Built, and new in 0.1.6 (0.1.5 has only the password):** a code from an authenticator app at the login, and a fresh code for each change on the Access page. To set it up: **Access → You → Set up authenticator**, over HTTPS, once all
nodes run 0.1.6 ([steps](06-access-control.md#adding-an-authenticator)). Also built: [backups from the console](11-backup.md#console-backups). **Not built, proposals only:** FIDO2 keys and passkeys, making a second factor compulsory, and the jobs in section 2 that are not built yet (upgrade and load from the console).

This page says how the secrets are kept and what that protects, and what is proposed. See also [current logins](06-access-control.md#64-logins-on-the-http-api-and-the-console), [backups](11-backup.md) and [upgrades](13-setup.md#4a-upgrading-nadb-upgrade).

## 1. A second factor at login

Authenticator codes are built, FIDO2 is an option for later. Both require HTTPS and a cluster with accounts and a key. A console token is given only after the password and the registered factor were checked.

**Authenticator app (TOTP).** Allow the node's own certificate and an IP address once the user accepts the browser warning. No private CA is required. Recommend trusted HTTPS. Without verifying the certificate, someone on the network can impersonate the node and relay both password and code in real time. They could also see the setup secret during enrolment. Compare the certificate fingerprint with the one on the machine through a separate trusted channel, especially if it changes.

Show the setup secret once and confirm a code. Accept the current 30-second step or either neighbour. Atomically record the highest accepted step per factor across all nodes, including enrolment and approvals. Reject it and earlier steps. If clocks drift, correct them or use another factor. A node with a wrong clock may reject a fresh code. See [RFC 6238](https://www.rfc-editor.org/rfc/rfc6238#section-5) and [NIST on one-time passwords](https://pages.nist.gov/800-63-4/sp800-63b.html#sec3).

**FIDO2 key or passkey (proposal).** Require browser-trusted HTTPS and a stable DNS name across failover. An IP literal cannot serve as the relying party ID. Use the name as that ID. Check the exact origin including port, challenge, signature, user presence and verification. Use maintained libraries. See [WebAuthn](https://www.w3.org/TR/webauthn-3/#rp-id).

### Where the setup secret lives

The phone and the verifier need the same random 20 bytes. During setup the browser sees those bytes as text and a QR code. Make the QR here, send nothing to a QR service, and keep the secret out of URLs, browser storage and caches. Anyone with a copy can make valid codes. Do not keep a screenshot.

Give each enrolment a random identifier. The account holds a marker and that identifier. Older consoles cannot match a password against the marked value. Store the factor separately under a private binary key outside the SQL tables. Seal the seed, last accepted time step and hashes of the ten random recovery codes together with AES-256-GCM. Use a fresh random 96-bit nonce on each write and bind the record to the account and enrolment. Only the sealed record goes to the log and data files. Both writes use instant durability. Removing or replacing a marker deletes its old sealed record in the same log entry. Backups leave the sealed records out and keep the account marker. Keep the seed and submitted codes out of SQL, diagnostics, metrics and audit messages.

Derive a dedicated encryption key from the cluster key with HKDF-SHA-256 and its own label. Store the cluster key apart from backups. The owner of any node can read that key or inspect memory and recover the seeds. A stolen node calls for new cluster keys and fresh enrolments. Passkey private keys stay on the authenticator.

After a restore the marker still requires a factor and the record is absent. Login stays blocked until root runs `nadb login reset NAME` on a node. The same applies if a key change makes a record unreadable. Enrol again promptly. Never retain a retired key just for logins.

### Attempts and recovery

The node and Peacekeeper reserve a password attempt for every name, including unknown names. Each limits failures to 10 per source and 30 per name per minute in memory. An older Peacekeeper leaves only the local limit. A correct password releases the reservation. A wrong one never counts against a code.

After a correct password the cluster persists wrong app codes in the sealed record. Keep the clocks in sync. The tenth failure starts a one-minute wait, then waits last 2, 4, 8, 16, 32 and finally 60 minutes each. Requests during a wait do not write. For one uninterrupted run of failures starting with clear counts, failure 16 can arrive after 63 minutes. In the first M whole minutes (M ≥ 64) this allows at most 16 + floor((M − 64) / 60) writes. That is 38 in 24 hours and 8,774 in 365 days.

Recovery codes have no wait and no limit per account. Otherwise somebody with the password could send wrong ones and keep the owner out. The limit is 10 per source and minute, in the Peacekeeper’s memory. A wrong one writes nothing to the cluster’s log; the node logs the refusal. Text that has the form of neither code is refused before the Peacekeeper is asked.

With a private random seed and three accepted steps, the [RFC 4226 model](https://www.rfc-editor.org/rfc/rfc4226#appendix-A.4.1) gives a conservative upper bound of 3 × 2148 / 2³¹ per app code. Multiplying by those counts bounds the chance of an accidental match at 0.01141% in a day and 2.633% in a year. Each of the ten independent recovery codes has 128 random bits. The corresponding bound per try is 10 / 2¹²⁸. A successful code, password change or local reset starts over. These bounds apply between resets, with correct clocks.

Wrong authenticator codes at login and when approving a change share one count, one wait and the bounds above. A password failure cannot use up the approval limit. Each recorded wrong approval also invalidates outstanding tickets. The node logs refusals without the submitted code.

**Lost phone.** Store the ten recovery codes away from the phone. A password and one unused recovery code grant a normal login. Recovery cannot approve replacing the authenticator. To enrol again without the original phone, one operator runs `nadb login reset NAME` locally as root on a node. Root already controls that machine. Revoke old factors, recovery codes, sessions and approvals cluster-wide. This removes the factor. Protect the password and enrol again immediately. Log the account, node, time and operator identity where available. A future version should show the reset on the console and notify the account owner. Never log secrets. After restoring old state, invalidate sessions, approvals and recovery codes and require re-enrolment.

**Policy (proposal).** An administrator with fresh approval can require a factor per account or cluster, including future accounts. Verify identity separately before issuing enrolment invitations. Require all nodes to enforce policy before enabling it.

**MySQL still accepts the password alone.** All SQL grants remain usable. Restrict network access, separate accounts and protect HTTP Basic monitoring separately. Keep job rights outside SQL and bind them to account identities. Require factors cluster-wide to cover new logins created by SQL administrators.

## 2. Approving one action

Access changes and authenticator replacement require an unused six-digit code. Each ticket binds the signed-in session, node, path and exact action for 60 seconds. A committed change of the factor record invalidates the ticket. A failed operation can spend a code. Check the result before retrying. See [HTTP access](06-access-control.md#approving-one-change).

**Proposal for future jobs:** show the exact job and consequences. Require a fresh factor even in an open session, including for remote factor and privilege changes. Bind a random challenge to the account, session, cluster, action, target and immutable parameters. Expire it after 60 seconds. Verify a new assertion or unused code. Recheck rights and state, then consume the challenge and queue one job in a single replicated transaction. Reject edits and repeats. On uncertain completion look up the job ID. Record decisions and outcomes off-node. A code alone cannot prove what the user saw.

### Smallest safe first versions (proposal)

Of these only the backup is built ([how it works](11-backup.md#console-backups)). Each needs its own permission and the one-action approval above.

- **Upgrade** one node to one signed release after local operator approval. A local helper, off by default, verifies the signature with a pinned key and checks the platform, version and file digest. Fix the service locally. Reject arbitrary commands, paths, URLs and downgrades. Lock upgrades cluster-wide and repeat order, health, space and rollback checks.
- **Back up** to one fixed destination. The node verifies the file. Operators should encrypt it separately and retain independent immutable copies. Use separate restore credentials, test restores and allow no browser download.
- **Load** one size-limited dump into an isolated empty database. Bind approval to file digest and target. Restrict grants, enforce quotas and refuse administrative statements. Verify counts and checksums. Leave publication to a separate manual decision.

| Job | Stolen password | Stolen open browser | One compromised node |
|---|---|---|---|
| Upgrade | Can disrupt SQL within grants. Cannot approve an upgrade. | Can request approval. Cannot authorise a restart alone. | Can fake readiness or control its own helper. Keep other helpers and signing keys independent. |
| Backup | May read permitted SQL data. Cannot request an archive. | Can see permitted history. Cannot start or redirect a backup alone. | Can leak data or supply bad rows. Protect earlier copies independently. |
| Load | May still write through SQL. Cannot approve a load. | Can stage a file within limits. Cannot approve or swap the reviewed file. | Can change local data or reports. Verify independently before publication. |

The browser column assumes the thief cannot use the authenticator. A hostile node can serve a false page, capture sessions and misuse the shared cluster key. Treat the cluster as compromised. Isolate it, rotate credentials and verify from an independent machine.
