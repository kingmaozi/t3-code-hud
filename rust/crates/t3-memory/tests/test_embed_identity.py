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
        settings = [
            node for node in module.body if isinstance(node, ast.Assign)
            and isinstance(node.targets[0], ast.Name)
            and node.targets[0].id in {
                "MICRO_BATCH_SIZE", "HIGH_PRIORITY_BURST", "MICRO_BATCH_WINDOW_SEC", "scheduler",
            }
        ]
        module.body = [
            node for node in module.body
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))
            and node.name in {
                "_model_identity", "health", "models", "embeddings", "trim", "_trim_sync",
                "_get_peak_rss_mb", "_get_rss_mb", "_darwin_rss_reader",
                "_maybe_schedule_rss_fuse", "_metal_thread", "_watch_disconnect",
                "_batch_window_sec", "_is_high_priority", "_EmbedJob", "_EmbedScheduler",
                "switch_model",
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
            "os": SimpleNamespace(sysconf=Mock(return_value=4096), environ={}),
            "mx": Mock(),
            "gc": Mock(),
            "_schedule_rss_fuse_restart": Mock(),
            "EmbeddingRequest": object,
            "Request": object,
            "_snapshot_memory_limits": Mock(return_value={}),
            "state": {"model": object(), "model_id": "org/model", "served_name": "short", "native_dim": 2},
            "embed_texts": Mock(side_effect=self._infer),
        }
        for node in ast.walk(module):
            if isinstance(node, ast.Name) and node.id.isupper():
                context[node.id] = 0
            if isinstance(node, ast.Name) and node.id.startswith("_get_"):
                context[node.id] = lambda: 0
        module.body.extend(settings)
        exec(compile(module, str(source), "exec"), context)
        self.context = context

    @staticmethod
    def _infer(texts, dimensions, input_type):
        vectors = [SimpleNamespace(tolist=lambda t=t: [t]) for t in texts]
        return vectors, [len(t) for t in texts], 0.001

    def _embed(self, texts, kind="query", dim=None, request=None):
        req = SimpleNamespace(input=texts, dimensions=dim, input_type=kind)
        return self.context["embeddings"](req, request)

    def _check_result(self, result, texts):
        self.assertEqual([row["embedding"] for row in result["data"]], [[t] for t in texts])
        self.assertEqual([row["index"] for row in result["data"]], list(range(len(texts))))
        tokens = sum(map(len, texts))
        self.assertEqual(result["usage"], {"prompt_tokens": tokens, "total_tokens": tokens})

    def _pause_first_batch(self):
        loop = asyncio.get_running_loop()
        entered = asyncio.Event()
        release = threading.Event()
        calls = []

        def infer(texts, dimensions, kind):
            calls.append((list(texts), self.context["state"]["model_id"]))
            if len(calls) == 1:
                loop.call_soon_threadsafe(entered.set)
                if not release.wait(5):
                    raise TimeoutError("first slice was never released")
            return self._infer(texts, dimensions, kind)

        self.context["embed_texts"] = infer
        self.addCleanup(release.set)
        return entered, release, calls

    async def test_online_preempts_between_background_slices(self):
        entered, release, calls = self._pause_first_batch()
        docs = [f"doc{i}" for i in range(16)]
        bg = asyncio.create_task(self._embed(docs, "document"))
        await asyncio.wait_for(entered.wait(), 2)
        completed = []

        async def online():
            result = await self._embed("search")
            completed.append(len(calls))
            return result

        query = asyncio.create_task(online())
        await asyncio.sleep(0)
        self.assertEqual((await self.context["health"]())["queued_high"], 1)
        release.set()
        result, batch = await asyncio.wait_for(asyncio.gather(query, bg), 5)
        self.assertEqual(completed, [2])
        self.assertEqual([texts for texts, _ in calls], [docs[:8], ["search"], docs[8:]])
        self._check_result(result, ["search"])
        self._check_result(batch, docs)
        self.assertEqual((await self.context["health"]())["preempted_slices"], 1)

    async def test_coalesces_normalized_queries_and_splits_usage(self):
        ctx = self.context
        self.assertEqual(ctx["MICRO_BATCH_WINDOW_SEC"], 0.006)
        ctx["os"].environ["T3_EMBED_BATCH_WINDOW_MS"] = "9"
        self.assertEqual(ctx["_batch_window_sec"](), 0.009)
        groups = [["a"], ["bb", "ccc"], ["long text", "d", "e"]]
        first = asyncio.create_task(self._embed("a", " QUERY ", 2))
        await asyncio.sleep(0)
        await asyncio.sleep(0)
        results = await asyncio.gather(first, *(self._embed(g, dim=2) for g in groups[1:]))
        ctx["embed_texts"].assert_called_once_with(sum(groups, []), 2, "query")
        for result, group in zip(results, groups):
            self._check_result(result, group)
        self.assertEqual((await ctx["health"]())["coalesced_batches"], 1)

    async def test_incompatible_keys_and_priorities_stay_separate(self):
        entries = [(["a"], "query", 1), (["b"], "query", 2), (["c"], "document", 1),
                   (["d", "e"], "document", 1), (["f"], None, 1), (["g"], "query", 1)]
        results = await asyncio.gather(*(self._embed(*entry) for entry in entries))
        for result, (texts, _, _) in zip(results, entries):
            self._check_result(result, texts)
        self.assertEqual([c.args for c in self.context["embed_texts"].call_args_list], [
            (["a", "g"], 1, "query"), (["b"], 2, "query"),
            (["c"], 1, "document"), (["f"], 1, None), (["d", "e"], 1, "document"),
        ])

    async def test_cancelled_and_disconnected_waiters_are_not_computed(self):
        entered, release, calls = self._pause_first_batch()
        first = asyncio.create_task(self._embed("busy"))
        await asyncio.wait_for(entered.wait(), 2)
        messages = asyncio.Queue()
        lost = asyncio.create_task(self._embed("lost", request=SimpleNamespace(receive=messages.get)))
        cancelled = asyncio.create_task(self._embed("cancel"))
        kept = [asyncio.create_task(self._embed(t)) for t in ("a", "bb")]
        await asyncio.sleep(0)
        self.assertEqual((await self.context["health"]())["queued_high"], 4)
        cancelled.cancel()
        messages.put_nowait({"type": "http.disconnect"})
        for task in (lost, cancelled):
            with self.assertRaises(asyncio.CancelledError):
                await asyncio.wait_for(task, 1)
        release.set()
        _, a, b = await asyncio.wait_for(asyncio.gather(first, *kept), 5)
        self._check_result(a, ["a"])
        self._check_result(b, ["bb"])
        self.assertEqual([texts for texts, _ in calls], [["busy"], ["a", "bb"]])

    async def test_continuous_queries_yield_to_background_every_four_rounds(self):
        docs = [str(i) for i in range(16)]
        queries = [[str(i)] * 8 for i in range(10)]
        results = await asyncio.gather(self._embed(docs, None), *(self._embed(q) for q in queries))
        calls = self.context["embed_texts"].call_args_list
        self.assertEqual([i for i, c in enumerate(calls) if c.args[2] is None], [4, 9])
        self.assertTrue(all(len(c.args[0]) == 8 for c in calls))
        self._check_result(results[0], docs)

    async def test_cancelled_inflight_member_keeps_other_offsets_and_trim_lock(self):
        entered, release, calls = self._pause_first_batch()
        first = asyncio.create_task(self._embed(["x", "yy"]))
        second = asyncio.create_task(self._embed("survivor"))
        await asyncio.wait_for(entered.wait(), 2)
        first.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await first
        trim = asyncio.create_task(self.context["trim"]())
        await asyncio.sleep(0)
        self.assertFalse(trim.done())
        self.context["mx"].clear_cache.assert_not_called()
        release.set()
        result, trimmed = await asyncio.wait_for(asyncio.gather(second, trim), 5)
        self.assertTrue(trimmed["ok"])
        self.assertEqual(calls, [(["x", "yy", "survivor"], "org/model")])
        self._check_result(result, ["survivor"])

    async def test_cancelled_switch_keeps_metal_exclusive_until_load_finishes(self):
        ctx = self.context
        loop = asyncio.get_running_loop()
        entered = asyncio.Event()
        release = threading.Event()

        def load(model_id):
            loop.call_soon_threadsafe(entered.set)
            if not release.wait(5):
                raise TimeoutError("model load was never released")
            return object(), object(), 3

        ctx["_load_model_sync"] = load
        switch = asyncio.create_task(ctx["switch_model"]({"modelId": "org/new"}))
        await asyncio.wait_for(entered.wait(), 2)
        try:
            switch.cancel()
            query = asyncio.create_task(self._embed(["q"] * 8))
            await asyncio.sleep(0)
            self.assertTrue(ctx["lock"].locked())
            self.assertFalse(switch.done())
            ctx["embed_texts"].assert_not_called()
        finally:
            release.set()
        with self.assertRaises(asyncio.CancelledError):
            await asyncio.wait_for(switch, 5)
        self.assertEqual((await asyncio.wait_for(query, 5))["modelId"], "org/new")

    async def test_model_switch_recomputes_partial_batch_and_preserves_waiters(self):
        ctx = self.context
        entered, release, calls = self._pause_first_batch()
        docs = [f"doc{i}" for i in range(16)]
        bg = asyncio.create_task(self._embed(docs, "document"))
        await asyncio.wait_for(entered.wait(), 2)
        ctx["_load_model_sync"] = Mock(return_value=(object(), object(), 3))
        switch = asyncio.create_task(ctx["switch_model"]({"modelId": "org/new"}))
        query = asyncio.create_task(self._embed("waiting"))
        await asyncio.sleep(0)
        ctx["_load_model_sync"].assert_not_called()
        release.set()
        result, online, batch = await asyncio.wait_for(asyncio.gather(switch, query, bg), 5)
        self.assertTrue(result["ok"])
        self.assertEqual(calls, [(docs[:8], "org/model"), (["waiting"], "org/new"),
                                 (docs[:8], "org/new"), (docs[8:], "org/new")])
        for response in (online, batch):
            self.assertEqual(response["modelFingerprint"], "org/new::dim=3")
        self._check_result(batch, docs)
        self._check_result(online, ["waiting"])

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
            return self._infer(*_)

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
