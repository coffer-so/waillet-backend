import hashlib
import unittest
from deploy.enrollment import statement


class Enrollment(unittest.TestCase):
    signer = "So11111111111111111111111111111111111111112"

    def test_only_digest_enters_query(self):
        for verb, days, expected in (("grant", 7, "INSERT"), ("revoke", None, "DELETE"),
                                     ("status", None, "SELECT")):
            sql = statement(verb, self.signer, days)
            self.assertTrue(sql.startswith(expected))
            self.assertIn(hashlib.sha256(self.signer.encode()).hexdigest(), sql)
            self.assertNotIn(self.signer, sql)

    def test_no_custom_sql_or_unbounded_grant(self):
        for key in ["1" * 32, "1" * 31 + "z" * 3, "", self.signer + " ", "0" * 44,
                    "short", "untrusted words", "a" * 31 + "'"]:
            with self.assertRaises(ValueError):
                statement("status", key)
        for verb, days in [("grant", 0), ("grant", None), ("grant", 91), ("grant", "50"),
                           ("grant", True), ("other", 3), ("revoke", 1), ("status", 1)]:
            with self.assertRaises(ValueError):
                statement(verb, self.signer, days)
