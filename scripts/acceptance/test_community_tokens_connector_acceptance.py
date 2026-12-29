import importlib.util
import os
import subprocess
import sys
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "connector_acceptance", Path(__file__).with_name("community_tokens_connector_acceptance.py")
)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


def row(pid, ppid, created):
    return {"pid": pid, "ppid": ppid, "created": created, "exe": "x", "cmd": "x"}


class ProcessTreeTests(unittest.TestCase):
    def test_a_process_older_than_its_supposed_parent_is_not_in_the_tree(self):
        # Windows gave the agent the PID of the process that started 7000.
        agent, child, grandchild = row(6200, 10, 50), row(80, 6200, 60), row(90, 80, 60)
        stranger, below_it = row(7000, 6200, 20), row(7100, 7000, 70)
        rows = [below_it, stranger, grandchild, child, agent]
        self.assertEqual(module.tree(6200, rows), [agent, child, grandchild])
        self.assertEqual(module.tree(1, rows), [])

    def test_a_new_process_with_the_pid_of_an_ended_one_is_not_that_one(self):
        agent, child = row(6200, 10, 50), row(80, 6200, 60)
        self.assertEqual(module.alive([agent, child], [row(6200, 10, 90), child]), [child])

    @unittest.skipUnless(sys.platform in ("linux", "win32"), "reads /proc or CIM")
    def test_a_real_child_is_in_the_tree_until_it_ends(self):
        child = subprocess.Popen([sys.executable, "-c", "input()"], stdin=subprocess.PIPE)
        try:
            members = module.tree(os.getpid())
            mine = [member for member in members if member["pid"] == child.pid]
            self.assertEqual(len(mine), 1)
            self.assertEqual(module.alive(mine), mine)
        finally:
            child.communicate(b"\n", timeout=30)
        module.wait_ended("the child ended", mine)


if __name__ == "__main__":
    unittest.main()
