"""Exercise the real handlers offline without importing MLX or starting a server."""
import ast
import asyncio
import ctypes
import functools
import mmap
import resource
import sys
import threading
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, mock_open, patch


class IdentityContract(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        source = Path(__file__).resolve().parents[4] / "src" / "embed-server.py"
        module = ast.parse(source.read_text(encoding="utf-8"))
        module.body = [
            node for node in module.body
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
            and node.name in {
                "_model_identity", "health", "models", "embeddings", "trim", "_trim_sync",
                "_get_peak_rss_mb", "_get_rss_mb", "_darwin_rss_reader",
                "_maybe_schedule_rss_fuse", "_metal_thread",
            }
        ]
        for node in module.body:
            if node.name != "_darwin_rss_reader":
                node.decorator_list = []
        context = {
            "asyncio": asyncio,
            "functools": functools,
            "sys": sys,
            "lock": asyncio.Lock(),
            "resource": SimpleNamespace(RUSAGE_SELF=0, getrusage=lambda _: SimpleNamespace(ru_maxrss=1048576)),
            "subprocess": Mock(),
            "os": SimpleNamespace(sysconf=Mock(return_value=4096)),
            "mx": Mock(),
            "gc": Mock(),
            "_schedule_rss_fuse_restart": Mock(),
            "EmbeddingRequest": object,
            "state": {"model": object(), "model_id": "org/model", "served_name": "short", "native_dim": 2},
            "embed_texts": lambda *_: ([SimpleNamespace(tolist=lambda: [1.0, 0.0])], 1, 0.0),
        }
        for node in ast.walk(module):
            if isinstance(node, ast.Name) and node.id.isupper():
                context[node.id] = 0
            if isinstance(node, ast.Name) and node.id.startswith("_get_"):
                context[node.id] = lambda: 0
        exec(compile(module, str(source), "exec"), context)
        self.context = context

    @unittest.skipUnless(sys.platform == "darwin", "requires Mach task_info")
    def test_darwin_rss_drops_after_unmap_without_fork(self):
        ctx = self.context
        ctx["resource"] = resource
        rss = ctx["_get_rss_mb"]
        peak = ctx["_get_peak_rss_mb"]
        with patch("subprocess.Popen") as popen, patch("ctypes.CDLL", wraps=ctypes.CDLL) as load:
            before = rss()
            with mmap.mmap(-1, 32 * 1024**2) as region:
                for offset in range(0, len(region), mmap.PAGESIZE):
                    region[offset] = 1
                during = rss()
                high = peak()
            after = rss()
        self.assertGreater(during - before, 24)
        self.assertGreater(during - after, 24)
        self.assertGreater(high - after, 24)
        self.assertGreaterEqual(peak(), high)
        load.assert_called_once_with("/usr/lib/libSystem.B.dylib")
        popen.assert_not_called()
        self.assertEqual(ctx["subprocess"].mock_calls, [])

    def test_linux_rss_uses_resident_pages_without_fork(self):
        ctx = self.context
        ctx["open"] = mock_open(read_data="4096  384 12 0 0 0 0\n")
        ctx["os"].sysconf.return_value = 16384
        with patch.object(sys, "platform", "linux"), patch("subprocess.Popen") as popen:
            self.assertEqual(ctx["_get_rss_mb"](), 6.0)
        self.assertEqual(ctx["open"].call_args.args[0], "/proc/self/statm")
        ctx["os"].sysconf.assert_called_once_with("SC_PAGE_SIZE")
        popen.assert_not_called()
        self.assertEqual(ctx["subprocess"].mock_calls, [])

    def test_rss_falls_back_to_peak_when_live_query_fails(self):
        self.context["open"] = Mock(side_effect=OSError)
        for platform, expected in [("darwin", 1.0), ("linux", 1024.0), ("other", 1024.0)]:
            with patch.object(sys, "platform", platform), patch("ctypes.CDLL", side_effect=OSError):
                self.assertEqual(self.context["_get_rss_mb"](), expected)
        self.assertEqual(self.context["subprocess"].mock_calls, [])

    async def test_lowered_fuse_ignores_reclaimed_peak(self):
        ctx = self.context
        ctx.update(CEILING_MB=256, RSS_FUSE_MB=768)
        restart = ctx["_schedule_rss_fuse_restart"]
        with patch.object(sys, "platform", "linux"):
            ctx["open"] = mock_open(read_data="500000 131072\n")  # 512 MiB live, 1024 MiB peak
            self.assertFalse(ctx["_maybe_schedule_rss_fuse"]())
            health = await ctx["health"]()
            for field in ("rssMb", "processRssMb", "rss_mb"):
                self.assertEqual(health[field], 512)
            for field in ("peakRssMb", "peak_rss_mb"):
                self.assertEqual(health[field], 1024)
            trim = await ctx["trim"]()
            self.assertEqual(trim["before"]["rss_mb"], 512)
            self.assertEqual(trim["after"]["rss_mb"], 512)
            ctx["open"] = mock_open(read_data="500000 196608\n")  # exactly at fuse
            self.assertFalse(ctx["_maybe_schedule_rss_fuse"]())
            restart.assert_not_called()
            ctx["open"] = mock_open(read_data="500000 196864\n")  # 769 MiB
            self.assertTrue(ctx["_maybe_schedule_rss_fuse"]())
            restart.assert_called_once_with()

    async def test_trim_waits_for_inference_and_runs_off_loop(self):
        await self._check_trim(cancel=False)

    async def test_cancelled_inference_keeps_lock_until_worker_returns(self):
        await self._check_trim(cancel=True)

    async def _check_trim(self, cancel):
        ctx = self.context
        loop = asyncio.get_running_loop()
        entered = asyncio.Event()
        released = threading.Event()
        events = []

        def infer(*_):
            loop.call_soon_threadsafe(entered.set)
            if not released.wait(5):
                raise TimeoutError("inference was never released")
            return [], 1, 0.0

        ctx["embed_texts"] = infer
        ctx["mx"].clear_cache.side_effect = lambda: events.append(("clear", threading.get_ident()))
        ctx["gc"].collect.side_effect = lambda: events.append(("gc", threading.get_ident()))
        req = SimpleNamespace(input="test", dimensions=None, input_type="document")
        embedding = asyncio.create_task(ctx["embeddings"](req))
        await asyncio.wait_for(entered.wait(), 2)
        if cancel:
            embedding.cancel()
            await asyncio.sleep(0)
        trim = asyncio.create_task(ctx["trim"]())
        try:
            await asyncio.sleep(0)
            self.assertTrue(ctx["lock"].locked())
            self.assertFalse(trim.done())
            self.assertEqual(events, [])
        finally:
            released.set()
            batch, result = await asyncio.wait_for(
                asyncio.gather(embedding, trim, return_exceptions=True), 5
            )
        if cancel:
            self.assertIsInstance(batch, asyncio.CancelledError)
        else:
            self.assertEqual(batch["object"], "list")
        self.assertTrue(result["ok"])
        self.assertEqual([name for name, _ in events], ["clear", "gc"])
        self.assertTrue(all(tid != threading.get_ident() for _, tid in events))

    async def test_health_degraded_when_model_and_rollback_fail(self):
        self.context["state"].update(model=None, native_dim=None)
        health = await self.context["health"]()
        self.assertIs(health["ok"], False)
        self.assertEqual(health["status"], "degraded")
        self.assertIsNone(health["modelFingerprint"])
        self.assertEqual(await self.context["models"](), {"object": "list", "data": []})

    async def test_health_matches_batch_with_distinct_alias(self):
        context = self.context
        request = SimpleNamespace(input="test", dimensions=None, input_type="document")
        health = await context["health"]()
        self.assertIs(health["ok"], True)
        self.assertEqual(health["status"], "ok")
        self.assertEqual(
            await context["models"](),
            {"object": "list", "data": [{"id": "short", "object": "model", "owned_by": "local"}]},
        )
        for data in [health, await context["embeddings"](request)]:
            self.assertEqual(data["modelId"], "org/model")
            self.assertEqual(data["modelFingerprint"], "org/model::dim=2")
            self.assertEqual(data["servedName"], "short")
            self.assertEqual(data["model"], "short")


if __name__ == "__main__":
    unittest.main()
