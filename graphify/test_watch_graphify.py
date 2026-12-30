import unittest
from unittest.mock import patch
from subprocess import CompletedProcess

from watch_graphify import relevant, update


class WatchTests(unittest.TestCase):
    def test_sources_and_workspace_manifests(self):
        for name in ("Cargo.toml", "Cargo.lock", "build.rs", "rust/ui/Cargo.toml",
                     "crates/game/src/bin/start.rs", "Program/App.xaml", "Program.Tests/New.cs",
                     "tools/scripts/setup.py", ".github/workflows/release.yml"):
            self.assertTrue(relevant(name), name)

    def test_generated_and_user_files_are_ignored(self):
        for name in ("target/build.rs", r"rust\target\debug\out\generated.rs",
                     "Program/obj/temp.cs", "Program/App_wpftmp.csproj", "tools/probe/bin/demo.dll",
                     "graphify/local/graph.json", "Minecraft/Packs/ui.rs",
                     "LocalSources/engine/Cargo.toml", "artifacts/agent-runs/test/src/lib.rs"):
            self.assertFalse(relevant(name), name)

    @patch("watch_graphify.subprocess.run")
    def test_current_graph_skips_extraction(self, run):
        run.return_value = CompletedProcess([], 0, "")
        self.assertTrue(update())
        self.assertEqual(run.call_count, 1)
        self.assertEqual(run.call_args.args[0][-2:], ["-WorkingTree", "-Check"])

    @patch("watch_graphify.subprocess.run")
    def test_changed_sources_rebuild(self, run):
        run.side_effect = [CompletedProcess([], 1, ""), CompletedProcess([], 0, "updated")]
        with self.assertLogs(level="INFO") as logs:
            self.assertTrue(update())
        self.assertIn("Updated graphify/local/graph.json", logs.output[-1])
        self.assertEqual(run.call_count, 2)
        self.assertEqual(run.call_args.args[0][-1], "-WorkingTree")


if __name__ == "__main__":
    unittest.main()
