"""Run from the checkout with Python 3 and a z3 CLI on PATH."""
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
PROOFS = ROOT / "proofs"

# These are source drift checks. A change requires inspecting the translation.
BINDINGS = {
    "server/schema.sql": [
        "nonce uuid PRIMARY KEY",
        "PRIMARY KEY (address, device)",
        "CHECK (jsonb_array_length(history) <= 6)",
    ],
    "server/src/auth.rs": [
        "key.verify_strict(challenge_text(&p.address, p.device, &p.nonce).as_bytes(), &sig,)",
        "DELETE FROM challenges WHERE nonce=$1 AND address=$2 AND device=$3 AND expires_at>now()",
        ".bind(nonce).bind(&p.address).bind(p.device).execute(&self.pool)",
        "if consumed.rows_affected() != 1 { return Err(Failure::Unauthorized); }",
        "ON CONFLICT(address,device) DO UPDATE SET",
        "session=CASE WHEN $4 OR chats.expires_at<=now() THEN excluded.session ELSE chats.session END",
        "history=CASE WHEN $4 OR chats.expires_at<=now() THEN '[]'::jsonb ELSE chats.history END",
        ".bind(&c.sub).bind(c.device).bind(Uuid::new_v4()).bind(reset)",
        "if chat.history.len() >= 6 { chat.history.pop_front(); } chat.history.push_back((q,a));",
        "UPDATE chats SET history=$1, revision=revision+1,",
        "WHERE address=$2 AND device=$3 AND session=$4 AND revision=$5 AND expires_at>now()",
        ".bind(DbJson(chat.history)).bind(&c.sub).bind(c.device).bind(chat.id).bind(chat.revision)",
        "if res.rows_affected()!=1 { return Err(Failure::Conflict); }",
    ],
    "server/src/chain.rs": [
        "let n = units(&transfer.amount, decimals)?;",
        "let from=get_associated_token_address(sender,&mint);",
        "let to=get_associated_token_address(recipient,&mint);",
        "let mut data=vec![12];data.extend_from_slice(&n.to_le_bytes());data.push(decimals);",
        "program_id:SPL, accounts:vec![AccountMeta::new(from,false),AccountMeta::new_readonly(mint,false),"
        "AccountMeta::new(to,false),AccountMeta::new_readonly(*sender,true),],data,",
        "solana_system_interface::instruction::transfer(sender,recipient,n)",
        "Message::new_with_blockhash(&[ix], Some(sender), &block)",
        "if msg.account_keys.len()!=if transfer.mint.is_some(){5}else{3}",
        "message: STANDARD.encode(msg.serialize())",
    ],
}

# A broken guard or field should give a concrete SAT counterexample.
MUTATIONS = {
    "login-replay": [
        ("(and present (not firstOK))", "present"),
        ("(= owner a)", "true"),
        ("(= device d)", "true"),
        ("(> expiry t)", "(>= expiry t)"),
    ],
    "session-isolation": [
        ("(= device install)", "true"),
        ("(= owner savedOwner)", "true"),
        ("(= device savedDevice)", "true"),
        ("(= currentSid savedSid)", "true"),
        ("(= actualRev savedRev)", "true"),
        ("(ite rotate 0 turns)", "turns"),
        ("(>= currentTurns 6)", "(> currentTurns 6)"),
    ],
    "exact-signing": [
        ("#x0c", "#x03"),
        ("#x02000000", "#x03000000"),
        ("(little amount)", "amount"),
        ("(ite srcFirst 2 1)", "(ite srcFirst 1 2)"),
    ],
}


def solve(query, expected):
    run = subprocess.run(
        ["z3", "-in", "-T:15"], input=query + "\n(check-sat)\n",
        capture_output=True, timeout=20, text=True, check=True,
    )
    if run.stderr or run.stdout.strip() != expected:
        raise ValueError(f"Expected {expected}, got {run.stdout} {run.stderr}")


def check():
    for path, markers in BINDINGS.items():
        code = "".join((ROOT / path).read_text().split())
        for marker in markers:
            if "".join(marker.split()) not in code:
                raise ValueError(f"Revisit assumption in {path} about {marker}")
    inventory = json.loads((PROOFS / "properties.json").read_text())
    if inventory.keys() != MUTATIONS.keys():
        raise ValueError("Update the inventory and mutation cases together")
    for name, paths in inventory.items():
        domain = (ROOT / paths["domain"]).read_text()
        violation = (ROOT / paths["violation"]).read_text()
        solve(domain, "sat")
        solve(domain + "\n" + violation, "unsat")
        for before, after in MUTATIONS[name]:
            if domain.count(before) != 1 and before != "(little amount)":
                raise ValueError(f"Update mutation for {before}")
            solve(domain.replace(before, after) + "\n" + violation, "sat")
        print(name, "passed,", len(MUTATIONS[name]), "counterexample mutations detected")


if __name__ == "__main__":
    check()
