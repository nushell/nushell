"""Executable authoring cases using a single offline relation on three routes."""

from pathlib import Path
import shutil
import unittest

from author import load_family, load_inventories, report
from probe import NuParser

HERE = Path(__file__).parent


class LookupTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not (nu := shutil.which("nu")):
            raise RuntimeError("lookup edit checks require nu on PATH")
        cls.nu = NuParser(nu)
        cls.declarations = (HERE / "kube-resources.spec").read_text()
        cls.specs = load_family(cls.declarations)
        cls.inventories = load_inventories(HERE / "kube-resources.json")

    def check(self, line, *, inventories=None, specs=None):
        return report(specs or self.specs, line, self.nu,
                      inventories=self.inventories if inventories is None else inventories)

    def test_one_relation_on_three_routes_with_differently_named_slots(self):
        for route, slot in [("get", "name"), ("delete", "object"), ("describe", "selected")]:
            with self.subTest(route=route):
                line = f"^kubectl {route} pod we⌶junk -n prod --context=demo | lines"
                lines = self.check(line)
                self.assertIn(f"owner=kubectl/{route}/{slot}/positional ", lines[0])
                self.assertIn("context=demo@", lines[1])
                self.assertIn("namespace=prod@", lines[1])
                edited = line.replace("we⌶junk", "web-0")
                self.assertEqual(lines[2:], [f"offer=web-0 edited={edited!r}"])

    def test_each_retained_input_and_alternate_inventory_changes_result(self):
        line = "^kubectl get pod we⌶ --namespace prod --context demo"
        for old, new, expected in [
            ("pod", "deployment", "web-blue"),
            ("prod", "dev", "web-preview"),
            ("demo", "qa", "web-canary"),
        ]:
            with self.subTest(input=old):
                changed = line.replace(old, new)
                self.assertEqual(self.check(changed)[2:], [f"offer={expected} edited={changed.replace('we⌶', expected)!r}"])
        relation = self.inventories["kube.resources"]
        next_inventory = {"kube.resources": {**relation, "revision": "fixture-2",
                          "rows": {("demo", "prod", "pod"): ("web-1",)}}}
        self.assertIn("fixture-2", self.check(line, inventories=next_inventory)[1])
        self.assertTrue(self.check(line, inventories=next_inventory)[2].startswith("offer=web-1 "))

    def test_missing_opaque_unindexed_and_closed_empty_are_distinct(self):
        prefix = "^kubectl get pod we⌶"
        for suffix, expected in [
            (" --context demo", "owned-missing relation=kube.resources input=namespace slot=--namespace"),
            (" --namespace $ns --context demo", "owned-opaque"),
            (" -n prod -n dev --context demo", "reason=ambiguous-input:--namespace"),
            (" -n absent --context demo", "reason=unindexed-key"),
            (" -n empty --context demo", "owned-empty relation=kube.resources@fixture-1"),
            (" -n prod --context demo --unrecognized", "reason=unproved-option"),
        ]:
            with self.subTest(suffix=suffix):
                lines = self.check(prefix + suffix)
                self.assertIn(expected, "\n".join(lines))
                self.assertFalse(any(line.startswith("offer=") for line in lines))

    def test_wrong_role_and_noncanonical_slot_report_different_errors(self):
        with self.assertRaisesRegex(ValueError, "requires a different canonical scalar slot: -n"):
            load_family(self.declarations.replace("namespace: --namespace", "namespace: -n", 1))
        specs = load_family(self.declarations.replace("namespace: --namespace", "ns: --namespace", 1))
        lines = self.check("^kubectl get pod we⌶ -n prod --context demo", specs=specs)
        self.assertEqual(lines[1:], ["owned-opaque relation=kube.resources reason=misbound-inputs"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
