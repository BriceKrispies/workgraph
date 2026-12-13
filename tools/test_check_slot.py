"""Checks that the gate takes the heavy slot before any budgeted step, so its time budgets measure
only the time it is granted: `python -m unittest tools/test_check_slot.py`."""

import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check  # noqa: E402


class SlotCommand(unittest.TestCase):
    def test_wraps_the_gate_in_slot_run_with_its_own_arguments(self):
        wrapped = check.slot_command(["--tests"], {}, "workgraph", True, "WG-9")
        self.assertEqual(wrapped[:3], ["workgraph", "slot", "run"])
        self.assertIn("--task", wrapped)
        self.assertEqual(wrapped[wrapped.index("--") + 1], sys.executable)
        self.assertEqual(wrapped[-1], "--tests")

    def test_runs_directly_inside_a_slot_without_slot_support_or_without_workgraph(self):
        self.assertIsNone(check.slot_command([], {check.SLOT_TOKEN_VAR: "heavy-1"}, "workgraph", True))
        self.assertIsNone(check.slot_command([], {}, "workgraph", False))
        self.assertIsNone(check.slot_command([], {}, None, True))


class BudgetStartsWhenGranted(unittest.TestCase):
    def test_no_step_runs_before_the_slot_is_granted(self):
        calls = []

        def fake_run(argv, **_):
            calls.append(argv)
            return mock.Mock(returncode=0)

        with mock.patch.object(check.subprocess, "run", fake_run), \
                mock.patch.object(check, "installed_has_slot", return_value=True), \
                mock.patch.object(check.shutil, "which", return_value="workgraph"), \
                mock.patch.object(check, "step") as step, \
                mock.patch.object(check, "test_step") as test_step, \
                mock.patch.dict(check.os.environ, {}, clear=False), \
                mock.patch.object(sys, "argv", ["check.py", "--tests"]):
            check.os.environ.pop(check.SLOT_TOKEN_VAR, None)
            with self.assertRaises(SystemExit) as stop:
                check.main()
        self.assertEqual(stop.exception.code, 0)
        self.assertEqual(calls[0][:3], ["workgraph", "slot", "run"])
        step.assert_not_called()
        test_step.assert_not_called()


if __name__ == "__main__":
    unittest.main()
