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
