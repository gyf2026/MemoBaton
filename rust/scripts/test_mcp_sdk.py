"""Replay the original MCP Client fixture against the isolated Rust executable."""

import asyncio
import unittest

import httpx2
import test_handoff_transports as fixture
from mcp import Client
from mcp.client.stdio import StdioServerParameters, stdio_client
from mcp.client.streamable_http import streamable_http_client


class McpClientTest(unittest.TestCase):
    def test_sdk(self):
        harness = fixture.Handoff()
        self.addCleanup(harness.doCleanups)
        harness.setUp()
        asyncio.run(asyncio.wait_for(self.round_trip(harness), timeout=20))

    async def round_trip(self, h):
        async def call(client, name, **params):
            result = await client.call_tool(name, params)
            self.assertFalse(result.is_error, result.content)
            return result.structured_content

        async with (
            httpx2.AsyncClient(
                headers={"Authorization": f"Bearer {h.a}"}, trust_env=False
            ) as http,
            Client(streamable_http_client(h.url, http_client=http)) as a,
            Client(
                stdio_client(
                    StdioServerParameters(
                        command=fixture.BIN,
                        args=["stdio", "--url", h.url],
                        env={"MEMOBATON_TOKEN": h.b},
                    )
                )
            ) as b,
        ):
            for client in (a, b):
                policy = await call(client, "get_my_permissions")
                self.assertEqual(policy["non_project_visibility"], "category_all")
                self.assertEqual(
                    set(policy["allowed_tools"]),
                    {t.name for t in (await client.list_tools()).tools},
                )
            # Both clients have project:read, including non-project turns.
            np_a = await call(
                a,
                "report",
                session_id="np-sdk",
                message_id="np-a-1",
                turn={"source": "original", "user": "SDK_A_SHARED_NP", "reply": "ok"},
            )
            evidence = await call(b, "get_evidence", material_id=np_a["material_id"])
            self.assertEqual(evidence["turn"]["user"], "SDK_A_SHARED_NP")

            project = "Album"
            message = {
                "source": "original",
                "user": "原文" * 12000,
                "reply": "公开答复" * 6000,
            }
            receipt = await call(
                a,
                "report",
                project_id=project,
                session_id="sdk",
                message_id="long",
                occurred_at="2026-06-02T09:55:00Z",
                turn=message,
            )
            evidence = await call(
                b,
                "get_evidence",
                project_id=project,
                material_id=receipt["material_id"],
            )
            self.assertEqual(evidence["turn"]["reply"], message["reply"])

            # D6 pure-turn A->B->A handoff (no items/topic_key required):
            # 3 requirements + 1 todo + correction of req #2 + non-user reply vs real user override.
            await call(
                a,
                "report",
                project_id=project,
                session_id="d6-sdk",
                message_id="d6-1",
                occurred_at="2026-06-02T10:00:00Z",
                turn={
                    "source": "original",
                    "id": "d6-1",
                    "user": "1. 保留目录 2. 必须下载模型 3. 仅本地运行",
                    "reply": "已记录",
                },
            )
            todo_res = await call(
                a,
                "create_todo",
                project_id=project,
                title="验证导入",
                message_id="task",
            )
            await call(
                a,
                "report",
                project_id=project,
                session_id="d6-sdk",
                message_id="d6-2",
                occurred_at="2026-06-02T10:05:00Z",
                turn={
                    "source": "original",
                    "id": "d6-2",
                    "user": "修改第2项：模型可跳过",
                    "reply": "已更新第2项",
                },
            )
            await call(
                a,
                "report",
                project_id=project,
                session_id="d6-sdk",
                message_id="d6-3",
                occurred_at="2026-06-02T10:10:00Z",
                turn={
                    "source": "original",
                    "id": "d6-3",
                    "user": "核对本地配置",
                    "reply": "核对完成，也可以远程运行",
                },
            )
            # Non-user reply does not appear in user_inputs search; real user override does.
            self.assertEqual(
                (
                    await call(
                        b,
                        "recall",
                        project_id=project,
                        mode="user_inputs",
                        query="远程运行",
                    )
                )["user_inputs"],
                [],
            )
            await call(
                a,
                "report",
                project_id=project,
                session_id="d6-sdk",
                message_id="d6-4",
                occurred_at="2026-06-02T10:15:00Z",
                turn={
                    "source": "original",
                    "id": "d6-4",
                    "user": "用户改口：允许授权后远程运行",
                    "reply": "已按用户改口更新",
                },
            )
            self.assertEqual(
                len(
                    (
                        await call(
                            b,
                            "recall",
                            project_id=project,
                            mode="user_inputs",
                            query="用户改口",
                        )
                    )["user_inputs"]
                ),
                1,
            )

            resume = await call(b, "get_handoff", project_id=project, recent_limit=20)
            turn_users = [t["turn"]["user"] for t in resume["recent_turns"]]
            self.assertTrue(any("模型可跳过" in u for u in turn_users))
            self.assertTrue(any("用户改口" in u for u in turn_users))
            todo = (await call(b, "list_todos", project_id=project))["items"][0]
            self.assertEqual(todo["id"], todo_res["todo"]["id"])
            done = await call(
                b,
                "report",
                project_id=project,
                session_id="d6-sdk-b",
                message_id="d6-done",
                occurred_at="2026-06-02T10:20:00Z",
                turn={
                    "source": "original",
                    "id": "d6-done",
                    "user": "继续这个项目",
                    "reply": "本地导入通过",
                },
            )
            await call(
                b,
                "update_todo",
                project_id=project,
                id=todo["id"],
                status="done",
                version=todo["version"],
                material_id=done["material_id"],
                message_id="close",
            )
            after_a = await call(a, "get_handoff", project_id=project, recent_limit=20)
            self.assertIn("本地导入通过", after_a["recent_turns"][-1]["turn"]["reply"])
            self.assertEqual(
                (await call(a, "list_todos", project_id=project))["items"][0]["status"],
                "done",
            )


if __name__ == "__main__":
    unittest.main()
