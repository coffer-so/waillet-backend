"""Run from the checkout with Python 3 and a z3 CLI on PATH."""
import json
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
PROOFS = ROOT / "proofs"

# These are source drift checks. A change requires inspecting the translation.
BINDINGS = {
    "server/schema.sql": [
        "nonce uuid PRIMARY KEY",
        "wallet_hash bytea PRIMARY KEY",
        "PRIMARY KEY (ip_hash, admitted_at)",
        "PRIMARY KEY (address, device)",
        "CHECK (jsonb_array_length(history) <= 24)",
    ],
    "server/src/usage.rs": [
        "let ceiling = if faq || guest {self.share(75)} else {self.limit};",
        "let faq_limit = self.share(35);",
        "let guest_limit = self.share(40);",
        "u.input_tokens::numeric + u.output_tokens + u.reserved_tokens + EXCLUDED.reserved_tokens <= $4::bigint",
        "u.faq_charged::numeric + EXCLUDED.faq_charged <= $5::bigint",
        "u.guest_charged::numeric + EXCLUDED.guest_charged <= $6::bigint",
    ],
    "server/src/faq_limit.rs": [
        "LOCK TABLE faq_events IN EXCLUSIVE MODE",
        "SELECT clock_timestamp() AS ts, sha256($1) AS peer",
        "max(admitted_at) + interval '5 seconds' AS cooldown",
        "CASE WHEN count(*) >= 60 THEN min(admitted_at) + interval '1 hour' END AS hourly",
        "WHERE ip_hash = peer AND admitted_at > ts - interval '1 hour'",
        "CASE WHEN count(*) >= 50 THEN min(admitted_at) + interval '60 seconds' END AS global_reset",
        "WHERE admitted_at > ts - interval '60 seconds'",
        "ceil(extract(epoch FROM greatest(ts,cooldown,hourly,global_reset) - ts))",
        "SELECT peer, ts FROM decision WHERE wait_seconds = 0",
        ".bind(ip.to_canonical().to_string().as_bytes())",
        "tx.commit().await?; if wait > 0 {Err(Failure::Retry(wait as u32))}",
    ],
    "server/src/faq.rs": ["s.store.admit_faq(ip).await?;"],
    "server/src/lib.rs": [
        "let admission = s.store.begin_chat(&c.sub).await?;let _slot = s.memory.reserve_wallet(ip, &c.sub, enrolled)?;",
        "admission.commit().await.map_err(Failure::from)?;",
        "services.meter = services.meter.as_ref().map(|m| m.for_wallet(enrolled));",
        "upstream::bounded(chat_turn(&s, ip, c, q, chrome)).await",
    ],
    "server/src/auth.rs": [
        "INSERT INTO chat_admissions AS a (wallet_hash, latest_at) VALUES (sha256($1), clock_timestamp())",
        "ON CONFLICT (wallet_hash) DO UPDATE SET previous_at = a.latest_at, latest_at = clock_timestamp()",
        "WHERE a.previous_at IS NULL OR a.previous_at <= clock_timestamp() - interval '60 seconds'",
        "DELETE FROM chat_admissions WHERE latest_at <= now() - interval '60 seconds'",
        "WHERE a.latest_at <= clock_timestamp() - interval '2 seconds'",
        "sqlx::query(if self.demo { ADMIT_DEMO } else { ADMIT_CHAT }).bind(address.as_bytes()).execute(&mut *tx)",
        "if result.rows_affected() != 1 { return Err(if self.demo {Failure::Retry(2)} else {Failure::Busy}); }",
        "key.verify_strict(challenge_text(&p.address, p.device, &p.nonce).as_bytes(), &sig,)",
        "DELETE FROM challenges WHERE nonce=$1 AND address=$2 AND device=$3 AND expires_at>now()",
        ".bind(nonce).bind(&p.address).bind(p.device).execute(&self.pool)",
        "if consumed.rows_affected() != 1 { return Err(Failure::Unauthorized); }",
        "ON CONFLICT(address,device) DO UPDATE SET",
        "session=CASE WHEN $4 OR chats.expires_at<=now() THEN excluded.session ELSE chats.session END",
        "history=CASE WHEN $4 OR chats.expires_at<=now() THEN '[]'::jsonb ELSE chats.history END",
        ".bind(&c.sub).bind(c.device).bind(Uuid::new_v4()).bind(reset)",
        "if chat.history.len() >= 24 { chat.history.pop_front(); } chat.history.push_back((q,a));",
        "UPDATE chats SET history=$1, revision=revision+1,",
        "WHERE address=$2 AND device=$3 AND session=$4 AND revision=$5 AND expires_at>now()",
        ".bind(DbJson(chat.history)).bind(&c.sub).bind(c.device).bind(chat.id).bind(chat.revision)",
        "if res.rows_affected()!=1 { return Err(Failure::Conflict); }",
    ],
    "server/src/session.rs": [
        "const DEMO_PER_MINUTE: usize = 80;",
        "const DEMO_PER_DAY: usize = 4_000;",
        "const DEMO_MATCH_MINUTE: usize = 60;",
        "const DEMO_MATCH_DAY: usize = 1_200;",
        "const DEMO_SLOTS: usize = 4;",
        "const DEMO_GUEST_SLOTS: usize = 2;",
        "inference: Semaphore::new(if demo { DEMO_SLOTS } else { 2 })",
        "guest: Semaphore::new(if demo { DEMO_GUEST_SLOTS } else { 1 })",
        "let permit = self.guest.try_acquire().map_err(|_| Failure::Busy)?;",
        "let global = self.reserve_as(ip, Some(address), true)?;",
        "if chat && self.demo { (&self.inference, &self.chat, DEMO_PER_DAY, DEMO_PER_MINUTE, DEMO_MATCH_MINUTE, DAY,) }",
        "(*net == ip && *open == guest) || (chat && address == owner.as_deref())",
        "list.iter().filter(|row| row.3).count() >= budget * 3 / 4",
        "minute.clone().filter(|row| row.3).count() >= burst * 3 / 4",
        "list.len() >= budget || minute.clone().count() >= burst || minute.filter(matching).count() >= per_ip",
        "list.iter().filter(matching).count() >= if self.demo { DEMO_MATCH_DAY } else { 30 }",
    ],
    "server/src/cards.rs": [
        "if let Some(request)=&plan",
        'let control=if eligible && expires>now {"review"}else{"preview"};',
        'let expires=(now+45).min(plan["deadline"].as_u64().unwrap_or(u64::MAX));',
        'if plan["chainId"]!=43114 || plan["from"]!=account',
        'if plan["network"]!="mainnet" || plan["sender"]!=account',
    ],
    "server/src/chain.rs": [
        "let n = units(&transfer.amount, decimals)?;",
        "let from=ata(sender,&mint,&program);",
        "let to=ata(recipient,&mint,&program);",
        "let mut data=vec![12];data.extend_from_slice(&n.to_le_bytes());data.push(decimals);",
        "program_id:program, accounts:vec![AccountMeta::new(from,false),AccountMeta::new_readonly(mint,false),"
        "AccountMeta::new(to,false),AccountMeta::new_readonly(*sender,true),],data,",
        "solana_system_interface::instruction::transfer(sender,recipient,n,)",
        "Message::new_with_blockhash(&instructions, Some(sender), &block)",
        "if msg.account_keys.len()!=expected_keys",
        "message: STANDARD.encode(msg.serialize())",
    ],
    "server/src/monitor.rs": [
        "pub struct Event {pub at:u64, pub kind:String, pub status:u16, pub ms:u64,}",
        "fn record(&self,kind:&'static str,status:u16,ms:u64,id:Option<Uuid>)",
        "let e=Event{at:now(),kind:kind.into(),status,ms,};",
        'serde_json::json!({"event":event,"request_id":request_id,"level":if event.status>=500',
        'println!("{}",log_line(&e,id));',
        'let kind=match req.extensions().get::<MatchedPath>().map(MatchedPath::as_str){'
        'Some("/v1/challenge")=>"challenge",Some("/v1/login")=>"login",'
        'Some("/v1/reset")=>"reset",Some("/v1/chat")=>"chat",Some("/v1/coffer/faq")=>"faq",Some("/v1/wallet")=>"wallet",'
        'Some("/health"|"/ready")=>"database",_=>"unknown",};let id=Uuid::new_v4();',
        "m.record(kind,response.status().as_u16(),start.elapsed().as_millis()as u64,Some(id),);",
        "SELECT count(DISTINCT address),count(*),"
        "(extract(epoch from pg_postmaster_start_time())*1000000)::bigint FROM chats WHERE expires_at>now()",
    ],
    "server/src/bin/telegram/heartbeat.rs": [
        "fs::metadata(path).and_then(|file| file.modified()).is_ok_and(|at| {"
        "SystemTime::now().duration_since(at).is_ok_and(|age| age < max_age)})",
        "fresh(watch, Duration::from_secs(20)) && fresh(poll, Duration::from_secs(75))",
        "i32::from(!healthy(Path::new(WATCH), Path::new(POLL)))",
    ],
    "server/src/bin/telegram.rs": [
        'bot.updates(name, &mut self.offset, state).await?;heartbeat::mark_poll();',
        'state.lock().unwrap().probe(value, started.elapsed());heartbeat::mark_watch();',
        'if std::env::args().nth(1).as_deref()==Some("--health")'
        '{std::process::exit(heartbeat::status());}',
        "||chat<=0||chat.unsigned_abs()>=1<<52{return None;}",
        ".no_proxy().redirect(Policy::none())",
        'if msg["chat"]["type"]!="private"||msg["chat"]["id"].as_i64()!=Some(chat)'
        '||msg["from"]["id"].as_i64()!=Some(chat)||msg["from"]["is_bot"]!=false{return None;}',
        "Some((cmd,target))if target.eq_ignore_ascii_case(name)=>cmd,Some(_)=>return None,",
        'matches!(cmd,"/start"|"/help"|"/stats"|"/status"|"/tokens"|"/usage"|"/chats"'
        '|"/users"|"/load"|"/health"|"/logs").then_some(cmd)',
        "if let Some(cmd)=command(update,self.chat,name)",
        "if out.replies.len()<10{let reply=render(cmd,out.latest.as_ref());out.replies.push_back(reply);}",
        'self.call("sendMessage",json!({"chat_id":self.chat,"text":text,'
        '"link_preview_options":{"is_disabled":true}}))',
        'let kind=match e.kind.as_str(){k@("challenge"|"login"|"wallet"|"chat"|"faq"|"reset"|"sweep"'
        '|"panic"|"model"|"rpc"|"mcp"|"jupiter"|"kamino"|"vybe"|"budget"|"database"'
        '|"startup"|"cancelled")=>k,_=>"unknown",};',
        'format!("{} · {kind} · status {} · {} ms",e.at,e.status,e.ms)',
        "s.logs.iter().rev().take(12).map(event_line)",
        "self.last_error=s.last_error.as_ref().map(event_line);",
        "let cooling=self.last_alert.is_some_and(|t|now.duration_since(t)<Duration::from_secs(60));",
        "if self.changes.is_empty()&&(self.errors==0||cooling){return None;}",
        "if self.errors>0{self.last_alert=Some(now);",
        "std::mem::take(&mut self.errors)",
        "self.alert(now).map(|text|(text,true)).or_else(||self.replies.pop_front().map(|text|(text,false)))",
        'body["parameters"]["retry_after"].as_u64().unwrap_or(30).clamp(1,u32::MAX as u64)',
        "Err(Failure::Retry(secs))=>{let delay=(5_u64<<attempt.min(6)).min(300);"
        "(alert||attempt<2,delay.max(secs))}",
        "Ok(())|Err(Failure::Permanent)=>(false,4),",
        "let mut attempt=0;loop{let result=bot.send(&text).await;",
        "let(retry,delay)=delivery_policy(result,alert,attempt);"
        "sleep(Duration::from_secs(delay)).await;if !retry{break;}attempt=attempt.saturating_add(1);",
    ],
}

# A broken guard or field should give a concrete SAT counterexample.
MUTATIONS = {
    "rich-review": [
        ("and explicit builderOK", "and (or modelView explicit) builderOK"),
        ("(not opened)", "true"),
        ("hasPlan bound", "hasPlan true"),
        ("card eligible", "card true"),
        ("(> expires now)", "(>= expires now)"),
        ("deadline (+ now 45)))", "deadline (+ now 46)))"),
    ],
    "protected-budget": [
        ("(= identity 2)", "true"),
        ("(= identity 2)", "false"),
        ("budget 75", "budget 76"),
        ("budget 35", "budget 36"),
        ("budget 40", "budget 41"),
        ("(<= (+ prior request) cap)", "true"),
        ("(ite permit (+ prior request) prior)", "(+ prior request)"),
    ],
    "demo-rate": [
        ("2000000", "1999999"),
        ("(<= lastAt (- now", "(< lastAt (- now"),
        ("(ite grant now lastAt)", "now"),
        ("(ite admit nextAt lastAt)", "nextAt"),
        ("(< guestSlots 2)", "(<= guestSlots 2)"),
        ("(< slots 4)", "(<= slots 4)"),
        ("(* totalMinute 3)", "(* totalMinute 4)"),
        ("(* totalDay 3)", "(* totalDay 4)"),
        ("(< minute totalMinute)", "true"),
        ("(< daily totalDay)", "true"),
        ("(< sameMinute 60)", "true"),
        ("(< sameDaily 1200)", "true"),
    ],
    "faq-rate": [
        ("(>= minuteCount 50)", "(> minuteCount 50)"),
        ("(>= hourCount 60)", "(> hourCount 60)"),
        ("5000000 newest", "4999999 newest"),
        ("5000000 newest", "5000001 newest"),
        ("(max2 hourly overall)", "overall"),
        ("999999", "0"),
        ("(ite grant 1 0)", "0"),
    ],
    "wallet-rate": [
        ("(not hasPrevious)", "true"),
        ("(<= previous limit)", "(< previous limit)"),
        ("(ite allowed latest previous)", "previous"),
        ("(ite allowed now latest)", "now"),
        ("(<= latest limit)", "(<= previous limit)"),
    ],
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
        ("(>= currentTurns 24)", "(> currentTurns 24)"),
    ],
    "exact-signing": [
        ("#x0c", "#x03"),
        ("#x02000000", "#x03000000"),
        ("(little amount)", "amount"),
        ("(ite srcFirst 2 1)", "(ite srcFirst 1 2)"),
    ],
    "telemetry-privacy": [
        ("(= chat owner)", "true"),
        ("(= sender owner)", "true"),
        ("(and privateChat", "(and true"),
        ("human correctTarget", "true correctTarget"),
        ("correctTarget recognized", "true recognized"),
        ("recognized))", "true))"),
        ("(< queued 10)", "(<= queued 10)"),
        ("recipient () Int owner", "recipient () Int sender"),
        ('"database" "unknown"', '"database" payload'),
        ('(ite (known k) k "unknown")', "k"),
    ],
    "watcher-health": [
        ("(and watchAlive pollAlive)", "(or watchAlive pollAlive)"),
        ("(and watchVisible ", "(and true "),
        ("(and pollVisible ", "(and true "),
        ("(>= watchAge 0)", "true"),
        ("(>= pollAge 0)", "true"),
        ("(< watchAge 20000000000)", "(<= watchAge 20000000000)"),
        ("(< pollAge 75000000000)", "(<= pollAge 75000000000)"),
        ("Bool probeCompleted)", "Bool (and probeCompleted apiAvailable))"),
        ("Bool updatesValidated)", "Bool identityValidated)"),
    ],
    "alert-rate": [
        ("(< age 60)", "(< age 59)"),
        ("(< age 60)", "(<= age 60)"),
        ("(not transition)", "true"),
        ("(ite summary 0 errors)", "0"),
        ("(ite summary 0 age)", "age"),
        ("(or previousSummary summary)", "previousSummary"),
        ("(> retryAfter backoff)", "false"),
        ("retryAfter backoff) 4", "retryAfter backoff) 0"),
        ("300 rawDelay", "299 rawDelay"),
        ("(or incident", "(or false"),
        ("(< attempt 2)", "(<= attempt 2)"),
        ("(and transient", "(and true"),
        ("(+ attempt 1)", "attempt"),
        ("4294967295) attempt", "4294967295) 0"),
    ],
}


def solve(query, expected):
    run = subprocess.run(
        ["z3", "-in", "-T:15"], input=query + "\n(check-sat)\n",
        capture_output=True, timeout=20, text=True, check=True,
    )
    if run.stderr or run.stdout.strip() != expected:
        raise ValueError(f"Expected {expected}, got {run.stdout} {run.stderr}")


def check_projection():
    # Reject extra text-bearing fields even when all original source markers survive.
    for path, name, types in [
        ("monitor.rs", "Snapshot", {"Uuid", "u64", "bool", "Option<bool>", "Usage",
                                    "Option<u64>", "Option<f64>", "Option<Event>", "Vec<Event>"}),
        ("usage.rs", "Usage", {"u64"}),
    ]:
        code = (ROOT / "server/src" / path).read_text()
        fields = code.split(f"pub struct {name} {{", 1)[1].split("}", 1)[0]
        fields = re.sub(r"//[^\n]*", "", fields)
        for field in fields.split(","):
            if field.strip() and field.partition(":")[2].strip() not in types:
                raise ValueError(f"Revisit {name} egress field {field.strip()}")
    bot = (ROOT / "server/src/bin/telegram.rs").read_text().partition("#[cfg(test)]")[0]
    if bot.count(".kind") != 1 or bot.count('"sendMessage"') != 1:
        raise ValueError("Revisit Telegram label projection and destinations")


def check():
    check_projection()
    for path, markers in BINDINGS.items():
        code = "".join((ROOT / path).read_text().partition("#[cfg(test)]")[0].split())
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
