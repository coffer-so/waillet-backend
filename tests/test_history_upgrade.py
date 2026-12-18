#!/usr/bin/env python3
"""Exercise the actual startup migration on a private, socket-only PostgreSQL."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


SCHEMA = Path(__file__).resolve().parents[1] / "server" / "schema.sql"
# Original unnamed constraint, so PostgreSQL assigns the original constraint name.
PREVIOUS = """
CREATE TABLE chats (
    address text NOT NULL,
    device uuid NOT NULL,
    session uuid NOT NULL,
    revision bigint NOT NULL DEFAULT 0,
    history jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_array_length(history) <= 6),
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (address, device)
);
INSERT INTO chats
SELECT 'fixture', gen_random_uuid(), gen_random_uuid(), 37,
       jsonb_agg(jsonb_build_array('вопрос ' || n, 'answer ' || n) ORDER BY n),
       now() + interval '12 hours'
FROM generate_series(1, 6) AS n;
"""
READ = "SELECT to_jsonb(c) FROM chats c WHERE expires_at > now();"
REJECT_NEXT = """
DO $$
BEGIN
    UPDATE chats SET history = history || '[["next","reply"]]'::jsonb;
    RAISE EXCEPTION 'history overflow was accepted';
EXCEPTION WHEN check_violation THEN NULL;
END $$;
"""


class HistoryUpgrade(unittest.TestCase):
    def test_existing_chat_survives_upgrade_and_restart(self):
        with tempfile.TemporaryDirectory(dir="/tmp", prefix="waillet-history-") as work:
            # Never inherit PGHOST, PGSERVICE, PGPASSWORD or application credentials.
            env = {"PATH": os.environ["PATH"], "HOME": work, "LC_ALL": "C",
                   "PGCLIENTENCODING": "UTF8"}
            db = str(Path(work) / "db")

            def run(*cmd, sql=None):
                return subprocess.run(cmd, check=True, env=env, input=sql,
                                      stdout=subprocess.PIPE, encoding="utf-8").stdout

            def execute(sql):
                return run("psql", "-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1",
                           "-h", work, "-p", "5432", "-U", "cwallet", "-d", "postgres",
                           sql="SET client_min_messages = warning;\n" + sql)

            run("initdb", "-D", db, "-U", "cwallet", "-A", "trust", "--no-locale", "-E", "UTF8")
            run("pg_ctl", "-D", db, "-l", str(Path(work) / "log"), "-w",
                "-o", f"-h '' -k {work} -p 5432", "start")
            try:
                migration = SCHEMA.read_text(encoding="utf-8")
                live = json.loads(execute(PREVIOUS + REJECT_NEXT + READ))
                self.assertEqual(len(live["history"]), 6)
                self.assertEqual(live["revision"], 37)
                self.assertEqual(json.loads(execute(migration + READ)), live)
                expanded = json.loads(execute("""
                    UPDATE chats SET history = history || (
                        SELECT jsonb_agg(jsonb_build_array(n::text, 'ok') ORDER BY n)
                        FROM generate_series(7, 24) AS n);
                """ + REJECT_NEXT + READ))
                live["history"].extend([[str(n), "ok"] for n in range(7, 25)])
                self.assertEqual(expanded, live)
                self.assertEqual(json.loads(execute(migration + REJECT_NEXT + READ)), live)
            finally:
                run("pg_ctl", "-D", db, "-m", "fast", "-w", "stop")


if __name__ == "__main__":
    unittest.main()
