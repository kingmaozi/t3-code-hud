"""Exercise the two real handlers offline without importing MLX or starting a server."""
import ast
import asyncio
import unittest
from pathlib import Path
from types import SimpleNamespace


class IdentityContract(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        source = Path(__file__).resolve().parents[4] / "src" / "embed-server.py"
        module = ast.parse(source.read_text(encoding="utf-8"))
        module.body = [
            node for node in module.body
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
            and node.name in {"_model_identity", "health", "models", "embeddings"}
        ]
        for node in module.body:
            node.decorator_list = []
        context = {
            "asyncio": asyncio,
            "lock": asyncio.Lock(),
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
