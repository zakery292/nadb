# 05 — Embedded nadb for offline-first apps (the phone app mobile)

Status: a concept, nothing built. Status of the work: `ROADMAP.md`. A concept for review.

Goal: the phone app works offline with a replica of the online database holding **only that user's data**. Reads and writes stay concurrent on the device, **including while it catches up** after being offline.

## 1. The honest constraint first

A phone that writes while offline cannot be part of the quorum: it is not reachable, so its writes cannot be ordered by the Peacekeeper when they happen. Two offline devices can therefore change the same thing. **Offline writes always need reconciliation.** The design question is only *how*, and who decides.

Ways to reconcile:

| Approach | Conflict rule | Problem |
|---|---|---|
| Row last-write-wins (most "sync" products) | The later timestamp wins per row or field | Device clocks lie, and intent is lost: two people adding hours to one timesheet keep only one addition |
| CRDTs (cr-sqlite and others) | Merge maths per column | Fine for counters and text; cannot enforce business rules ("a job cannot be clocked twice", foreign keys, permissions) |
| **Server-replayed mutations** (Replicache/Zero model) | The **server** re-runs each offline operation as a normal transaction, with all constraints and permissions | Mutations must be written as named operations, not raw row edits |

**Recommendation: server-replayed mutations.** The server stays the single, true-quorum source of truth (docs 02, 03), and business rules live in one place.

## 2. Shape

```
 server group (Peacekeeper + replicas, true quorum)
        │  per-user change feed (filtered log + positions)
        ▼
 ┌──────────── device: embedded nadb ────────────┐
 │  base layer:    server-confirmed rows, at     │
 │                 feed position P               │
 │  pending layer: local mutations not yet       │
 │                 confirmed, applied on top     │
 │  outbox:        those mutations, in order,    │
 │                 each with an id               │
 └───────────────────────────────────────────────┘
```

- **Reads** see base + pending, so the user sees their own offline work at once.
- **Writes** run a named mutation locally (for example `clock_in(job, at)`). It changes the pending layer and goes into the outbox, with no network needed.

## 3. Downstream: catching up

- The server offers a **per-user change feed**: the group's log filtered to the rows that user may see (their "shape"), each change tagged with the server log position.
- The device stores its position. Reconnecting means "send me everything after P": the same catch-up as a node rejoining a group, applied to a filtered log.
- If P is too old (the log was compacted), the server sends a snapshot of the shape, then the feed from that point.
- **When the shape changes** (the user gains or loses access to a job), the feed carries explicit "enter" and "leave" events, so rows are backfilled or deleted on the device. This is the hardest part of the downstream design and gets its own simulator tests.

## 4. Upstream: offline writes

1. On reconnect, the device sends its outbox in order. Every mutation carries a unique id, so a resend after a dropped connection is applied once (layer 4 of the reference application dedupe rules, the same idea).
2. The server runs each mutation as a normal transaction: foreign keys, uniqueness, permissions, business checks. The result is either accepted, with its log position, or rejected, with a reason.
3. The device **rebases**: it advances its base layer through the feed up to the positions of its accepted mutations, drops those from the pending layer, and re-runs any still-unsent mutations on top. Rejected ones are reported to the app, which shows them to the user ("this clock-in clashed with one made on another device").

Device clocks are never used for ordering. A mutation may carry the time the user *claims* ("clocked in at 07:58"), as data the server's rules can check.

## 5. Concurrency on the device (the SQLite pain this fixes)

- The device engine is the same MVCC engine as the server (doc 04).
- Catch-up applies the feed in **small background transactions**. The UI's reads and writes continue throughout, never blocked behind one long sync transaction and never hitting `SQLITE_BUSY`.
- Foreign keys are always enforced locally as well, so the device can never hold a state the server would reject on structure alone.

## 6. What it takes (work list)

| Item | Note |
|---|---|
| Embedded build of the engine | The core is sans-IO, so the same code runs in-process |
| Mobile packaging | A Rust static library for iOS and Android, a React Native JSI module, and an app size target under ~3 MB |
| Per-user feed + shapes on the server | Filtered log, enter/leave events, snapshots |
| Mutation registry | Named operations, defined once and run on both device and server (the same code, or a shared definition) |
| Outbox + rebase on the device | Including a crash in the middle of a rebase (simulator) |
| Encryption at rest | Phones get lost; SQLCipher-equivalent |
| Schema migrations on devices | Devices upgrade late; the feed must speak versions |
| Simulator: devices | Offline/online flapping, duplicate uploads, shape changes, checked for "the device converges to the server state" |

Prior art to learn from: PowerSync (SQLite + upload queue), ElectricSQL (shapes), Replicache/Zero (mutations + rebase). **What is new here:** the same MVCC engine on both ends (no SQLite lock), and a true-quorum server behind it.

## 7. What a typical app does today

A survey of an existing offline-capable app (details kept private) found the
usual pattern: pull by listing and diffing ids, offline writes kept as a
queue of replay-safe requests, every device write serialised because of
SQLite's "database is locked", foreign keys switched off because children can
arrive before parents, and readers able to see half-applied changes. Each of
these maps onto a part of this design: the per-user feed (§3), mutations
(§4), MVCC instead of a single write lock (doc 04), feed entries applied
atomically in commit order (FKs stay on), and versioned feeds (§6).

## 8. Order

This sits **after** the server side exists: a real cluster, the storage engine with MVCC, and the change feed. The device engine reuses all three. Designing the feed with shapes in mind now is cheap; building the mobile part first is not.
