# CWallet backend proof scope

Run `python3 proofs/check.py` from the repository root with Z3 on PATH. The checker verifies source markers and passes the SMT-LIB fragments to Z3. For each property the domain must be satisfiable and its conjunction with the asserted violation must be unsatisfiable. Each deliberate mutation must produce a satisfiable counterexample. The committed inventory also works with the closed-loop delivery SMT adapter.

These are manually translated, quantifier-free models. Unconstrained constants range over their full declared sorts. Textual drift checks bind key SQL predicates, Rust bind order and instruction constructors to the translation. A source change requires reviewing the correspondence even if those markers survive. Run `server/check.sh` as well for the Rust and PostgreSQL tests.

## Session isolation

The primary key in `server/schema.sql` permits at most one chat per address and installation. The model picks any existing row, any caller of `Store::current`, and an arbitrary pending write from `Store::save`. Rotation changes the session and empties the history for the selected key on reset or expiry. The update checks both identifiers, session UUID, revision and expiry. A stale completion cannot restore the previous chat. Two responses using the same snapshot cannot both commit. Successful saves preserve the six-pair bound.

Assume PostgreSQL serializes conflicting changes to a row, UUID generation does not reuse an old session, authenticated claims identify the caller and checked SQL revision updates succeed without overflow. The model covers one transition from an arbitrary valid row. Inserts start with an empty history and a fresh ID. Deletion removes the row and a later insert uses a fresh ID. The bounds and key isolation are preserved at each such step. The model does not cover logs, backups or external provider retention.

## Login replay

`Store::login` verifies the canonical transcript before issuing a conditional DELETE. The model considers any two attempts against one unique nonce in database deletion order. It allows unrelated owners, devices, signatures and statement timestamps. A successful first consumption removes the row. The second cannot redeem the same challenge, including under contention. A different first claimant cannot consume a challenge with mismatched ownership or device.

Assume correct Ed25519 verification of the signed challenge, unique nonces, no rollback of committed database state and atomic DELETE with the reported affected row count. The time bound concerns PostgreSQL statement transaction time. This does not establish JWT secrecy or prevent replay of a stolen, still-valid bearer token.

## Exact signing

The board label `exact-signing` covers the **unsigned backend transfer payload** at `chain::build`. The amount ranges over all nonzero u64 values already accepted by `chain::units`. SPL decimals range from 0 to 19. An independent byte decoder recovers the submitted amount from both the SystemProgram Transfer and SPL TransferChecked instruction data. The SPL check covers its opcode, decimals, owner, token account ordering and program index across both permutations of each sorted key group. The marker checks require the system transfer constructor to receive the original recipient and amount.

Assume standard Solana system instruction encoding, canonical associated token addresses, distinct keys as checked by the builder and correct SDK message serialization. The model excludes decimal text parsing, the SDK implementation itself, client approval, local signing, RPC responses, DeFi and EVM instructions. Recheck those separately before custody use.

## Telemetry privacy

The model considers one update and an independent alert. Replies require a private human sender and chat matching the same configured ID, a recognized command for this bot and queue capacity. Both message types use the configured destination. With the matched route, timing and status fixed, changing the private request content preserves the recorded event. Any unrecognized event label becomes `unknown` in both recent logs and incident summaries. The checker also inspects snapshot and usage field types, the two event render paths and the destination passed to `sendMessage`.

Assume Telegram authenticates the update fields, the operator provided the correct ID, and parsing, aggregate counters, fixed fault names and serialization work as reviewed. Numeric activity, status, timestamps and approved labels are released by design. The proof covers event projection and recipient selection. It excludes traffic analysis, host diagnostics, network confidentiality and arbitrary future logging sites.

## Alert rate

The model starts at an arbitrary outbox selection or send completion in one running bot. Error-only summaries wait 60 seconds after the last summary, retaining pending counts. A state transition may trigger an earlier summary. Success and permanent failure impose a four-second pause. Transient failures use capped exponential backoff from five to 300 seconds, extended as needed by the normalized retry delay, even on the final attempt. Incidents retry on transient errors. Command replies stop after three attempts.

Assume a single serial sender, monotonic time and completed sleeps. The modeled retry hint is already clamped to the supported positive 32-bit range. Batching uses selection time, so delivery timestamps can be closer together after a retry. The proof excludes bot restarts, scheduler precision, guaranteed delivery and other bot instances or API methods.

## Watcher health

Two independently sampled file ages represent the API checker and Telegram long poll. The health probe succeeds exactly when both markers are readable, in the past or present, and younger than their respective deadlines. The API checker marks a completed probe regardless of API availability. The Telegram worker marks only validated updates responses, including an empty update list after a successful long poll.

The model assumes private tmpfs, correct file timestamps and the two reviewed write sites. It allows negative ages after a clock correction. The result describes observed progress at the time of each read. It does not certify external delivery or wake a suspended machine.

## Wallet chat quota

For one authenticated subject, the first admission creates a row with one timestamp. The model begins with one or two stored timestamps and checks one subsequent atomic admission. Two timestamps in the last 60 seconds exclude a third. The oldest admission expires exactly at the boundary. A refusal preserves both times. Cleanup only forgets a row once its latest admission has expired. This translation assumes nondecreasing database time, unique address encodings, collision resistance and serialized updates to the same PostgreSQL row. Network counters and the mapping from a recovery phrase to potentially many addresses are outside this property.

## Anonymous Coffer FAQ quota

The model uses elapsed microseconds for the newest peer event and the oldest active events in the peer hour and global minute. A serial admission increments both counts exactly once if spacing and both quotas permit it. The retry value is the smallest nonnegative whole second that clears all three limits assuming no later traffic. PostgreSQL takes an exclusive table lock before a new READ COMMITTED statement computes all three windows. Assumptions include a nondecreasing clock, consistent event ages from SQL, correct proxy identity and collision resistance. Integration tests race two connection pools and exercise migration, restart, exact boundaries and cleanup.

## Demo mode and wallet review

The demo model checks two seconds between successive admissions on the same wallet row. It covers the process ceilings of 80 per minute, 4,000 per day and four concurrent requests. Guest wallets can use three quarters of each request window and two concurrent slots. A matching wallet or same-tier network is limited to 60 per minute and 1,200 per day. The model assumes accurate window counts, serialized admission, and rollback of the wallet reservation if the process gate refuses a request. Native tests cover admission under contention and shared networks.

The UI model checks that an untrusted view selection cannot independently create a review control. This assumes correct command parsing, builder validation, ownership and preflight classification. The wallet verifies all of them independently. The transfer model covers the final single-instruction transfer shape. ATA creation, multi-instruction account ordering, Token-2022 extensions, EVM simulation and real client behavior are outside that model. Native tests decode transfer bytes and exercise those builder paths.
