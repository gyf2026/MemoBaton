"""Rust black-box port of server/tests/test_handoff_transports.py. Synthetic projects only."""

import base64
import hashlib
import http.client
import json
import os
import socket
import sqlite3
import subprocess
import tempfile
import time
import unittest
import urllib.parse as url
from pathlib import Path

BIN = str(
    Path(__file__).resolve().parents[1]
    / "target"
    / "debug"
    / ("memobaton-server.exe" if os.name == "nt" else "memobaton-server")
)
ENV = {
    k: os.environ[k]
    for k in ("PATH", "SYSTEMROOT", "TEMP", "TMP", "TMPDIR")
    if k in os.environ
}


class Handoff(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.cli = [BIN, "--data-dir", tmp.name]
        self.owner = subprocess.check_output(
            self.cli + ["token", "create", "--name", "owner", "--scopes", "owner"],
            env=ENV,
            text=True,
        ).strip()
        self.start()
        for name in ("capture_http", "transcription", "insights"):
            self.request("/api/admin/plugins/" + name + "/disable", self.owner, {})
        self.a = self.token("A")
        self.b = self.token("B")
        # Project access is category-wide. Use a separate category for denial checks.
        self.other = self.request("/api/admin/tokens", self.owner, {
            "name": "other", "scopes": ["profile:read"],
        })["token"]
        self.bridges = {}

    def start(self):
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            self.port = sock.getsockname()[1]
        self.url = f"http://127.0.0.1:{self.port}/mcp"
        self.start_on_current_port()

    def start_on_current_port(self):
        self.server = subprocess.Popen(
            self.cli + ["--port", str(self.port), "--require-token"],
            env=ENV,
            stdout=subprocess.DEVNULL,
        )
        self.addCleanup(self.stop, self.server)
        for _ in range(100):
            try:
                self.request("/api/instance", None, None)
                break
            except ConnectionRefusedError:
                time.sleep(0.03)
        else:
            self.fail("server did not start")

    @staticmethod
    def stop(proc):
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=5)
        for stream in (proc.stdin, proc.stdout):
            if stream:
                stream.close()

    def request_method(self, method, path, token, body=None, expected=200, extra_headers=None, port=None):
        target_port = self.port if port is None else port
        conn = http.client.HTTPConnection("127.0.0.1", target_port, timeout=5)
        try:
            headers = {"Content-Type": "application/json"}
            if token:
                headers["Authorization"] = "Bearer " + token
            if token == self.owner:
                headers["X-MemoBaton-Admin"] = "1"
            if extra_headers:
                headers.update(extra_headers)
            conn.request(
                method,
                path,
                None if body is None else json.dumps(body),
                headers,
            )
            res = conn.getresponse()
            data = res.read()
            self.assertEqual(res.status, expected, (method, path, data[:200]))
            return json.loads(data or b"{}")
        finally:
            conn.close()

    def request(self, path, token, body, expected=200):
        return self.request_method(
            "GET" if body is None else "POST", path, token, body, expected
        )

    def token(self, name):
        return self.request(
            "/api/admin/tokens",
            self.owner,
            {
                "name": name,
                "scopes": [
                    "memory:read",
                    "memory:write",
                    "commitments:read",
                    "commitments:write",
                    "project:Album",
                ],
            },
        )["token"]

    def call(self, via, token, tool_name, **args):
        if via in ("skill", "context"):
            return self.request(
                ("/api/skill/tools/" if via == "skill" else "/api/context/")
                + tool_name,
                token,
                args,
            )
        req = {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": tool_name, "arguments": args},
        }
        if via == "stdio":
            if token not in self.bridges:
                proc = subprocess.Popen(
                    [BIN, "stdio", "--url", self.url],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    text=True,
                    env={**ENV, "MEMOBATON_TOKEN": token},
                )
                self.bridges[token] = proc
                self.addCleanup(self.stop, proc)
            proc = self.bridges[token]
            proc.stdin.write(json.dumps(req) + "\n")
            proc.stdin.flush()
            reply = json.loads(proc.stdout.readline())
        else:
            reply = self.request("/mcp", token, req)
        self.assertNotIn("error", reply)
        self.assertFalse(reply["result"]["isError"], reply)
        return reply["result"]["structuredContent"]

    def scenario(self, writer, reader):
        def a(name, **kw):
            return self.call(writer, self.a, name, project_id="Album", **kw)

        def b(name, **kw):
            return self.call(reader, self.b, name, project_id="Album", **kw)

        def item(kind, topic, text):
            return {"type": kind, "topic_key": topic, "statement": text}

        policy = a("get_my_permissions")
        self.assertIn("get_handoff", policy["allowed_tools"])
        self.assertEqual(policy["sync_policy"]["history_coverage"], "unknown")
        old = policy["policy_version"]
        self.request(
            "/api/admin/agents/policy",
            self.owner,
            {"zh": "保留出处", "sync_on_turn": True},
        )
        self.assertEqual(
            a("get_handoff", known_policy_version=old)["_memobaton_update"][
                "global_instructions"
            ],
            "保留出处",
        )
        if writer == "stdio":
            self.assertNotIn("_memobaton_update", a("get_handoff"))
            self.request("/api/admin/agents/policy", self.owner, {"zh": "核对来源"})
            self.assertEqual(a("get_handoff")["_memobaton_update"]["global_instructions"], "核对来源")
            self.assertNotIn("_memobaton_update", a("get_handoff"))
        initial = ["本地导入", "必须下载模型", "保留原文"]
        original = "、".join(initial)
        payload = {
            "session_id": "S",
            "source": "B",
            "turn": {"user": original, "source": "original", "id": "1"},
            "items": [
                item("decision", f"requirement:{i}", t) for i, t in enumerate(initial)
            ],
        }
        first = a("report", **payload)
        self.assertEqual(first["source"], policy["source"])
        self.assertEqual(first["source_description"], "B")
        self.assertTrue(a("report", **payload)["duplicate"])
        created = a(
            "create_todo",
            title="验证导入",
            message_id="todo",
            material_id=first["material_id"],
        )
        corrected = "模型下载可跳过"
        correction = a(
            "report",
            turn={"source": "original", "user": corrected, "id": "2"},
            items=[item("decision", "requirement:1", corrected)],
        )
        checkpoint = b("get_handoff")
        self.assertCountEqual(
            [h["statement"] for h in checkpoint["decisions"]],
            [*initial, corrected],
        )
        for h in checkpoint["decisions"]:
            evidence = b("get_evidence", material_id=h["material_id"])
            self.assertEqual(
                evidence["turn"]["user"],
                corrected if h["statement"] == corrected else original,
            )
        page = b("recall", mode="user_inputs", limit=1)
        self.assertEqual(page["user_inputs"][0]["text"], original)
        self.assertEqual(
            b("recall", mode="user_inputs", limit=1, cursor=page["next_cursor"])[
                "user_inputs"
            ][0]["text"],
            corrected,
        )
        cursor = b("list_changes")["cursor"]
        task = b("list_todos")["items"][0]
        self.assertEqual(task["id"], created["todo"]["id"])
        result = b(
            "report",
            message_id="result",
            items=[
                item("progress", "completed:import", "完成导入"),
                item("progress", "verification:import", "样本 9/9 通过"),
                item("next", "review", "等待用户验收"),
            ],
        )
        b(
            "update_todo",
            id=task["id"],
            version=task["version"],
            status="done",
            message_id="close",
            material_id=result["material_id"],
        )
        self.assertEqual(len(a("list_changes", cursor=cursor)["changes"]), 2)
        for proc in self.bridges.values():
            self.stop(proc)
        self.bridges.clear()
        self.stop(self.server)
        self.start()
        self.assertTrue(a("report", **payload)["duplicate"])
        after = a("get_handoff")
        self.assertEqual(after["recent_progress"][1]["statement"], "完成导入")
        self.assertEqual(after["recent_progress"][0]["statement"], "样本 9/9 通过")
        self.assertEqual(after["next"][0]["statement"], "等待用户验收")
        self.assertEqual(a("list_todos")["items"][0]["status"], "done")
        self.assertEqual(
            self.call("context", self.a, "list_todos")["items"][0]["material_id"],
            result["material_id"],
        )
        for name in [
            "get_handoff",
            "query_facts",
            "list_todos",
            "get_evidence",
            "list_changes",
            "report",
        ]:
            self.request(
                "/api/context/" + name,
                self.other,
                {"project_id": "Album", "material_id": correction["material_id"]},
                403,
            )
        self.request("/api/skill/tools/list_todos", self.other, {}, 403)
        self.assertEqual(b("get_handoff")["recent_progress"], after["recent_progress"])
        self.request("/api/admin/tokens/revoke", self.owner, {"name": "B"})
        for path in ["/api/skill/tools/get_handoff", "/api/context/list_todos", "/mcp"]:
            self.request(path, self.b, {}, 401)
        if reader == "stdio":
            proc = self.bridges[self.b]
            proc.stdin.write('{"jsonrpc":"2.0","method":"tools/list","id":9}\n')
            proc.stdin.flush()
            self.assertIn("error", json.loads(proc.stdout.readline()))

    def test_oauth_isolation_refresh_and_revoke(self):
        self.oauth_roundtrip(False)

    def test_oauth_client_revoke(self):
        self.oauth_roundtrip(True)

    def test_oauth_remote_issuer(self):
        base = "https://agent.example:8443"
        urls = [base, "https://other.example", "http://192.168.1.3", "https://path.example/p"]
        self.request("/api/admin/network/advertised", self.owner, {"urls": urls})
        options = self.request("/api/admin/connections/options", self.owner, None)
        self.assertEqual(options["oauth_issuers"], [self.url[:-4], *urls[:2]])
        meta = "/.well-known/oauth-authorization-server"
        for host, status in [("agent.example", 404), ("agent.example:8444", 404),
                             ("path.example", 404), ("192.168.1.3", 404), ("evil.example", 403)]:
            headers = {"Host": host, "X-Forwarded-Host": "agent.example:8443"}
            self.request_method("GET", meta, None, expected=status, extra_headers=headers)
        self.assertEqual(self.request_method("GET", meta, None, extra_headers={
            "Host": "other.example:443", "X-Forwarded-Host": "evil.example"
        })["issuer"], urls[1])
        self.oauth_roundtrip(True, base)

    def oauth_roundtrip(self, delete_client, remote=None):
        base = remote or self.url[:-4]
        resource = base + "/mcp"
        host = url.urlsplit(base).netloc

        def request(path, token, body, expected=200, authority=host):
            return self.request_method("GET" if body is None else "POST", path, token,
                                       body, expected, {"Host": authority})

        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        try:
            conn.request("POST", "/mcp", b"{}", {"Host": host})
            response = conn.getresponse()
            response.read()
            self.assertEqual(response.status, 401)
            self.assertEqual(response.getheader("www-authenticate"),
                             f'Bearer resource_metadata="{base}/.well-known/oauth-protected-resource/mcp"')
        finally:
            conn.close()
        endpoint = request("/.well-known/oauth-protected-resource/mcp", None, None)
        self.assertEqual(endpoint["resource"], resource)
        self.assertEqual(
            request("/.well-known/oauth-authorization-server", None, None)[
                "issuer"
            ],
            base,
        )
        identities = {
            r["name"]: r["id"]
            for r in self.request("/api/admin/tokens", self.owner, None)["tokens"]
        }
        uri = "http://127.0.0.1:34567/oauth/callback"

        if remote:
            uri = "https://client.example/callback"
            registration_data = {"token_id": identities["A"], "redirect_uri": uri, "issuer": base}
            request("/api/admin/oauth/clients", self.a, registration_data, 403)
            for redirect in ("http://client.example/callback", uri + "?q=1", uri + "#fragment"):
                self.request("/api/admin/oauth/clients", self.owner,
                             {**registration_data, "redirect_uri": redirect}, 400)
            for bad in ("https://evil.example", "https://agent.example", "http://192.168.1.3"):
                self.request("/api/admin/oauth/clients", self.owner,
                             {"token_id": identities["A"], "redirect_uri": uri, "issuer": bad}, 400)

        def registration(name, status=200):
            return self.request(
                "/api/admin/oauth/clients",
                self.owner,
                {"token_id": identities[name], "redirect_uri": uri, **({"issuer": base} if remote else {})},
                status,
            )

        registration("owner", 400)
        pair = registration("A")
        self.assertEqual(pair["issuer"], base)
        clients = self.request("/api/admin/oauth/clients", self.owner, None)["clients"]
        self.assertEqual(clients[0]["issuer"], base)
        self.assertNotIn("approval_secret", clients[0])
        cid = pair["client_id"]
        verifier = "x" * 64
        challenge = (
            base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest())
            .decode()
            .rstrip("=")
        )
        query = {
            "client_id": cid,
            "redirect_uri": uri,
            "state": "nonce",
            "resource": resource,
            "response_type": "code",
            "code_challenge": challenge,
            "code_challenge_method": "S256",
        }

        def form(path, data, expected, authority=host, origin=base):
            conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
            try:
                conn.request(
                    "POST" if data else "GET",
                    path,
                    url.urlencode(data) if data else None,
                    {
                        "Content-Type": "application/x-www-form-urlencoded",
                        "Host": authority,
                        "Origin": origin,
                    },
                )
                response = conn.getresponse()
                body = response.read()
                self.assertEqual(response.status, expected)
                return response.getheader("location") if expected == 303 else body
            finally:
                conn.close()

        auth = "/oauth/authorize?" + url.urlencode(query)
        form(
            "/oauth/authorize?"
            + url.urlencode({**query, "redirect_uri": uri + "/other"}),
            None,
            400,
        )
        self.assertNotIn(pair["approval_secret"].encode(), form(auth, None, 200))
        if remote:
            approval = {"approval_secret": pair["approval_secret"]}
            form(auth, approval, 400, origin="http://" + host)
            form(auth, approval, 403, origin="https://evil.example")
            other = "/oauth/authorize?" + url.urlencode({**query, "resource": "https://other.example/mcp"})
            form(other, approval, 400, "other.example", "https://other.example")
            form("/oauth/authorize?" + url.urlencode({**query, "code_challenge_method": "plain"}), None, 400)
        form(auth, {"approval_secret": "wrong"}, 400)
        location = form(auth, {"approval_secret": pair["approval_secret"]}, 303)
        self.assertEqual(location.split("?")[0], uri)
        callback = url.parse_qs(url.urlsplit(location).query)
        self.assertEqual(callback["state"], ["nonce"])
        self.assertEqual(callback["iss"], [base])
        grant = {
            "grant_type": "authorization_code",
            "code": callback["code"][0],
            "redirect_uri": uri,
            "client_id": cid,
            "code_verifier": verifier,
        }
        form("/oauth/token", {**grant, "code_verifier": "z" * 64}, 400)
        if remote:
            form("/oauth/token", grant, 400, "other.example", "https://other.example")
            form("/oauth/token", {**grant, "resource": self.url}, 400)
        tokens = json.loads(form("/oauth/token", grant, 200))
        token = tokens["access_token"]

        def principal(bearer):
            reply = request("/mcp", bearer, {
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "get_my_permissions", "arguments": {}},
            })
            return reply["result"]["structuredContent"]["principal"]

        self.assertEqual(principal(token), "A")
        self.assertEqual(principal(self.a), "A")
        if remote:
            self.request("/mcp", token, {}, 401)
            request("/mcp", token, {}, 401, "other.example")
        request("/api/skill/tools", token, None, 401)
        request("/api/context/get_handoff", token, {}, 401)
        request("/api/admin/tokens", token, None, 401)
        refresh = {
            "grant_type": "refresh_token",
            "client_id": cid,
            "refresh_token": tokens["refresh_token"],
        }
        if remote:
            form("/oauth/token", refresh, 400, "other.example", "https://other.example")
        new = json.loads(form("/oauth/token", refresh, 200))
        request("/mcp", token, {}, 401)
        self.assertEqual(principal(new["access_token"]), "A")
        if remote:
            second = registration("A")
            revoked = self.request_method(
                "DELETE", "/api/admin/oauth/clients/" + second["client_id"], self.owner
            )
            self.assertTrue(revoked["revoked"])
            self.request("/api/admin/network/advertised", self.owner, {"urls": ["https://other.example"]})
            self.request("/api/admin/network/advertised", self.owner, {"urls": [base]})
            self.assertEqual(self.request("/api/admin/oauth/clients", self.owner, None)["clients"], [])
        elif delete_client:
            self.assertTrue(
                self.call(
                    "http",
                    self.owner,
                    "delete_oauth_client",
                    client_id=cid,
                    confirm=True,
                )["revoked"]
            )
            self.assertEqual(
                self.call("http", self.a, "get_my_permissions")["principal"], "A"
            )
        else:
            self.request("/api/admin/tokens/revoke", self.owner, {"name": "A"})
        request("/mcp", new["access_token"], {}, 401)
        form("/oauth/token", {**refresh, "refresh_token": new["refresh_token"]}, 400)

    def test_transport_limit_counts_characters(self):
        turn = {"source": "original", "user": "🐬" * 100000, "reply": "🐬" * 100000}
        report = self.call(
            "http", self.a, "report", project_id="Album", message_id="max", turn=turn
        )
        self.assertEqual(report["turn"]["user"], turn["user"])
        retrieved = self.call(
            "stdio",
            self.b,
            "get_evidence",
            project_id="Album",
            material_id=report["material_id"],
        )
        self.assertEqual(retrieved["turn"]["reply"], turn["reply"])
        turn["reply"] += "x"
        self.request("/api/skill/tools/report", self.a, {"turn": turn}, 400)
        self.request(
            "/api/context/report",
            self.a,
            {"turn": {"source": "original", "user": "hello", "thinking": "hidden"}},
            400,
        )

    def test_review_discovery_and_direct_call(self):
        row = self.call("http", self.a, "report", project_id="Album", text="first")
        args = {"project_id": "Album", "fact_id": row["fact_ids"][0], "version": 0}
        update = self.call(
            "skill",
            self.a,
            "update_fact",
            **args,
            statement="second",
            reason="clarification",
        )
        self.assertEqual(update["fact"]["version"], 1)
        args.update(version=1, confirm=True)
        self.assertNotIn(
            "confirm_fact",
            self.call("stdio", self.a, "get_my_permissions")["allowed_tools"],
        )
        self.request("/api/skill/tools/confirm_fact", self.a, args, 403)
        self.assertEqual(
            self.call("http", self.owner, "confirm_fact", **args)["fact"]["state"],
            "confirmed",
        )
        self.assertEqual(
            self.call("stdio", self.b, "query_facts", project_id="Album")["hits"][0][
                "reported_statement"
            ],
            "first",
        )

    def test_dialogue_index_and_exact_project(self):
        for token in [self.a, self.b]:
            for i in range(2):
                self.call(
                    "stdio",
                    token,
                    "report",
                    project_id="Album",
                    session_id="shared",
                    message_id=str(i),
                    turn={
                        "source": "original",
                        "user": "原文" * 16000,
                        "reply": "答复" * 16000 + str(i),
                    },
                )
        self.request("/api/context/list_project_history", self.other, {}, 403)
        project = self.call("skill", self.a, "resolve_entity", name="Album")
        self.assertEqual(project["items"][0]["name"], "Album")
        index = self.call(
            "http",
            self.a,
            "list_agent_conversations",
            project_id="Album",
            client_sessions=[
                {"session_id": "shared"},
                {"session_id": "new"},
                {"session_id": "new"},
            ],
            index_complete=False,
        )
        self.assertEqual(len(index["items"]), 2)
        self.assertEqual(index["client_index"]["missing"], [{"session_id": "new"}])
        self.assertFalse(index["client_index"]["complete"])
        agent = index["items"][0]["agent"]
        timeline = self.call(
            "context",
            self.a,
            "list_agent_conversations",
            project_id="Album",
            agent=agent,
            topic="shared",
            limit=1,
        )
        self.assertEqual(
            timeline["items"][0]["material"]["turn"]["reply"], "答复" * 16000 + "1"
        )
        second = self.call(
            "skill",
            self.a,
            "list_agent_conversations",
            project_id="Album",
            agent=agent,
            topic="shared",
            limit=1,
            cursor=timeline["next_cursor"],
        )
        self.assertFalse(second["has_more"])
        self.assertEqual(second["items"][0]["material"]["message_id"], "0")
        history = self.call(
            "http", self.a, "list_project_history", project_id="Album", query="复1"
        )
        self.assertEqual(len(history["items"]), 2)

    def test_initial_project_entry_matches_discovery_and_execution(self):
        for scopes, readable in [(["memory:read"], True), (["memory:write"], False),
                                 (["memory:read", "memory:write"], True),
                                 (["commitments:read"], False)]:
            token = self.request("/api/admin/tokens", self.owner, {
                "name": "-".join(scopes), "scopes": ["project:Album", *scopes],
            })["token"]

            def rpc(method, **params):
                return self.request("/mcp", token, {
                    "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
                })["result"]

            greeting = rpc("initialize", protocolVersion="2025-03-26")["instructions"]
            self.assertIn("get_my_permissions", greeting)
            permissions = self.call("http", token, "get_my_permissions", lang="en")
            tools = {t["name"]: t for t in rpc("tools/list")["tools"]}
            self.assertEqual(set(tools), set(permissions["allowed_tools"]))
            for text in (greeting, permissions["instructions"], tools):
                self.assertEqual("get_handoff" in text, readable)
            self.assertEqual(permissions["projects"], [])
            project = "Album"
            result = rpc("tools/call", name="get_handoff", arguments={"project_id": project})
            if readable:
                self.assertIn(tools["get_handoff"]["description"], greeting)
                self.assertFalse(result["isError"])
                self.assertEqual(result["structuredContent"]["total_turns"], 0)
            else:
                self.assertTrue(result["isError"])
                self.assertIn("[permission_denied]", result["content"][0]["text"])
            self.request("/api/skill/tools/get_handoff", token, {"project_id": "Other"}, 200 if readable else 403)

    def test_grants_and_disabled_tools(self):
        def tools(token):
            names = {
                t["name"]
                for t in self.request(
                    "/mcp", token, {"jsonrpc": "2.0", "id": 1, "method": "tools/list"}
                )["result"]["tools"]
            }
            self.assertEqual(
                names,
                set(self.call("http", token, "get_my_permissions")["allowed_tools"]),
            )
            self.assertEqual(
                names,
                set(self.request("/api/skill/tools", token, None)["allowed_tools"]),
            )
            return names

        transcript = self.request("/api/admin/tokens", self.owner, {
            "name": "transcript", "scopes": ["transcript:read"],
        })["token"]
        self.assertTrue({"get_transcripts", "search_transcript"} <= tools(transcript))
        self.assertFalse({"get_conversation", "get_handoff", "report"} & tools(transcript))
        restricted = self.request("/api/admin/tokens", self.owner, {
            "name": "restricted", "scopes": ["project:read"],
        })["token"]
        self.assertIn("get_handoff", tools(restricted))
        for name in ["get_transcripts", "search_transcript", "get_conversation"]:
            self.assertNotIn(name, tools(restricted))
            self.request("/api/skill/tools/" + name, restricted, {}, 403)
        self.assertEqual(tools(self.a), {
            "get_my_permissions", "get_handoff", "report", "recall", "get_evidence",
            "list_todos", "create_todo", "update_todo",
        })
        context = self.call("context", self.a, "get_my_permissions")
        self.assertTrue({"list_agent_conversations", "list_project_history", "link_evidence"}
                        <= set(context["allowed_tools"]))
        for scope, expected in [
            (["memory:read"], {"get_handoff", "get_evidence", "recall"}),
            (["memory:write"], {"report"}),
            (["commitments:read"], {"list_todos"}),
            (["commitments:write"], {"create_todo"}),
            (["commitments:read", "commitments:write"], {"list_todos", "create_todo", "update_todo"}),
        ]:
            token = self.request("/api/admin/tokens", self.owner, {
                "name": "grant-" + "-".join(sorted(expected)), "scopes": ["project:Album", *scope],
            })["token"]
            self.assertEqual(tools(token), expected | {"get_my_permissions"})
            if "update_todo" not in expected:
                self.request("/api/skill/tools/update_todo", token, {"project_id": "Album"}, 403)
        self.assertTrue(
            {"get_settings", "list_connections", "list_oauth_clients"}
            <= tools(self.owner)
        )
        self.assertFalse(
            {"organize_now", "list_failed_materials", "retry_material"}
            & tools(self.owner)
        )
        for name in [
            "list_connections",
            "list_agent_grants",
            "revoke_connection",
            "get_settings",
            "list_oauth_clients",
            "search_transcript",
        ]:
            self.assertNotIn(name, tools(self.a))
            self.request("/api/context/" + name, self.a, {}, 403)
        self.request(
            "/api/skill/tools/retry_material", self.owner, {"material_id": 1}, 403
        )
        grants = self.call("http", self.owner, "list_agent_grants")["grants"]
        identity = next(g["id"] for g in grants if g["name"] == "B")
        self.assertTrue(
            self.call(
                "http",
                self.owner,
                "revoke_connection",
                name="B",
                token_id=identity,
                confirm=True,
            )["revoked"]
        )
        self.request("/mcp", self.b, {}, 401)

    def test_registration_deletion_no_secret_echo(self):
        identities = self.call("http", self.owner, "list_connections")["connections"]
        pair = self.request(
            "/api/admin/oauth/clients",
            self.owner,
            {
                "token_id": next(t["id"] for t in identities if t["name"] == "A"),
                "redirect_uri": "http://127.0.0.1:3000/callback",
            },
        )
        clients = self.call("http", self.owner, "list_oauth_clients")["clients"]
        self.assertNotIn(pair["approval_secret"], str(clients))
        self.assertEqual(clients[0]["client_id"], pair["client_id"])
        self.assertTrue(
            self.call(
                "http",
                self.owner,
                "delete_oauth_client",
                client_id=pair["client_id"],
                confirm=True,
            )["revoked"]
        )
        self.assertEqual(
            self.call("http", self.owner, "list_oauth_clients")["clients"], []
        )

    def test_policy_resource_and_scope(self):
        version = self.call("http", self.a, "get_my_permissions")["policy_version"]
        self.assertNotIn(
            "_memobaton_update",
            self.call("http", self.a, "get_handoff", known_policy_version=version),
        )
        resource = self.request(
            "/mcp",
            self.a,
            {
                "id": 1,
                "jsonrpc": "2.0",
                "method": "resources/read",
                "params": {"uri": "memobaton://policy/zh"},
            },
        )
        self.assertEqual(
            json.loads(resource["result"]["contents"][0]["text"])["policy_version"],
            version,
        )
        self.request("/api/admin/agents/policy", self.a, {"zh": "denied"}, 403)
        self.request(
            "/api/admin/tokens",
            self.owner,
            {"name": "invalid", "scopes": ["owner", "project:Album"]},
            400,
        )
        status = self.request("/api/status", self.owner, None)
        self.assertEqual(status["background_tasks"], [])
        self.assertFalse(any(status["model_configured"].values()))

    def test_stdio_policy_isolated_per_bridge(self):
        reader = self.request("/api/admin/tokens", self.owner, {
            "name": "reader", "scopes": ["project:Album", "memory:read"],
        })["token"]
        bridges = []
        for _ in range(2):
            policy = self.call("stdio", reader, "get_my_permissions")
            self.assertEqual(policy["reporting_guidance"], "")
            self.assertNotIn("update_todo", policy["instructions"])
            bridges.append(self.bridges.pop(reader))
        self.request("/api/admin/agents/policy", self.owner, {"zh": "核对出处", "sync_on_turn": True})
        for bridge in bridges:
            self.bridges[reader] = bridge
            notice = self.call("stdio", reader, "get_handoff", project_id="Album")["_memobaton_update"]
            self.assertEqual(notice["global_instructions"], "核对出处")
            self.assertFalse(notice["sync_policy"]["sync_on_turn"])
            self.assertEqual(notice["reporting_guidance"], "")
            self.assertNotIn("update_todo", notice["instructions"])
            self.assertNotIn("report", notice["allowed_tools"])
            self.assertNotIn("_memobaton_update", self.call("stdio", reader, "get_handoff", project_id="Album"))

    def test_stdio_first_read_after_core_restart(self):
        receipt = self.call(
            "skill", self.a, "report", project_id="Album", session_id="restart",
            message_id="before", turn={"user": "恢复读取"},
        )

        def read():
            result = self.call(
                "stdio", self.b, "recall", project_id="Album",
                mode="user_inputs", query="恢复读取",
            )
            self.assertEqual([t["material_id"] for t in result["user_inputs"]], [receipt["material_id"]])

        read()
        bridge = self.bridges[self.b]
        self.stop(self.server)
        self.start_on_current_port()
        read()
        self.assertIs(self.bridges[self.b], bridge)

    def test_write_only_receipt_records_persistence_without_exposing_turn(self):
        writer = self.request("/api/admin/tokens", self.owner, {
            "name": "writer", "scopes": ["memory:write", "project:Album"]
        })["token"]

        def send():
            return self.call(
                "skill", writer, "report", project_id="Album", session_id="result",
                message_id="done", turn={"user": "继续", "reply": "已完成导入"},
            )

        def recorded_at():
            agents = self.request("/api/admin/agents/activity", self.owner, None)["agents"]
            return next(a for a in agents if a["name"] == "writer")["observed"]["last_report_persisted"]

        receipt = send()
        self.assertNotIn("turn", receipt)
        stamp = recorded_at()
        self.assertTrue(stamp)
        self.assertTrue(send()["duplicate"])
        self.assertEqual(recorded_at(), stamp)
        evidence = self.call(
            "http", self.a, "get_evidence", project_id="Album", material_id=receipt["material_id"]
        )
        self.assertEqual(evidence["turn"]["reply"], "已完成导入")

    def test_connection_evidence_does_not_infer_adoption(self):
        def activity():
            rows = self.request("/api/admin/agents/activity", self.owner, None)[
                "agents"
            ]
            return next(row for row in rows if row["name"] == "A")

        self.assertIsNone(activity()["observed"]["last_connected"])
        version = self.call("http", self.a, "get_my_permissions")["policy_version"]
        self.assertIsNotNone(activity()["observed"]["last_connected"])
        self.assertIsNone(activity()["observed"]["last_report_persisted"])
        self.call(
            "http",
            self.a,
            "ack_sync_status",
            known_policy_version=version,
            session_index_complete=True,
        )
        self.call("skill", self.a, "report", project_id="Album", text="样本内容")
        observed = activity()["observed"]
        self.assertIsNotNone(observed["last_report_persisted"])
        self.assertIsNone(observed["last_search_hit"])
        self.call("http", self.a, "recall", project_id="Album", query="样本")
        row = activity()
        self.assertTrue(row["observed"]["last_search_hit"])
        self.assertEqual(row["history_coverage"], "unknown")
        self.assertEqual(row["adoption"], "unknown")
        self.assertEqual(row["client_read"], "unknown")
        self.assertNotIn("样本", json.dumps(row, ensure_ascii=False))
        self.request("/api/admin/agents/activity", self.a, None, 403)

    def test_snapshot_restore_in_clean_directory(self):
        # SQLite online backup includes committed WAL pages. Synthetic memory-only
        # fixture, not an export of model keys, audio, or an actual user's data.
        a = self.call(
            "skill",
            self.a,
            "report",
            project_id="Album",
            message_id="first",
            text="既有要求",
        )
        self.call(
            "http",
            self.b,
            "create_todo",
            project_id="Album",
            title="待复核",
            message_id="todo",
            material_id=a["material_id"],
        )
        self.request("/api/admin/tokens/revoke", self.owner, {"name": "other"})
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        source = sqlite3.connect(Path(self.cli[2]) / "memobaton.sqlite3")
        dest = sqlite3.connect(Path(tmp.name) / "memobaton.sqlite3")
        try:
            source.backup(dest)
            self.assertEqual(
                dest.execute("PRAGMA integrity_check").fetchall(), [("ok",)]
            )
            self.assertEqual(dest.execute("PRAGMA foreign_key_check").fetchall(), [])
        finally:
            source.close()
            dest.close()
        self.stop(self.server)
        self.cli[2] = tmp.name
        self.start()
        self.assertTrue(
            self.call(
                "http",
                self.a,
                "report",
                project_id="Album",
                message_id="first",
                text="既有要求",
            )["duplicate"]
        )
        self.assertEqual(
            self.call("context", self.b, "list_todos")["items"][0]["material_id"],
            a["material_id"],
        )
        self.request("/mcp", self.other, {}, 401)

    def test_http_stdio(self):
        self.scenario("http", "stdio")

    def test_stdio_http(self):
        self.scenario("stdio", "http")

    def test_http_skill(self):
        def assert_no_audio():
            components = self.request("/api/admin/plugins", self.owner, None)["components"]
            for name in ("mic", "capture_http", "transcription", "voiceprint"):
                self.assertFalse(components[name]["enabled"], name)
                self.assertFalse(components[name]["loaded"], name)
                self.assertEqual(components[name]["running_workers"], 0, name)
        assert_no_audio()
        self.scenario("http", "skill")  # includes server restart and result readback
        assert_no_audio()

    def test_skill_http(self):
        self.scenario("skill", "http")

    def test_d6_pure_turn_cross_agent_recent_and_repo_match(self):
        # Register project with git repo fingerprint and macOS workspace path.
        proj = self.request(
            "/api/projects",
            self.owner,
            {
                "id": "Album",
                "display_name": "Album App",
                "repo": "git@github.com:demo/album.git",
                "workspace_path": "/Users/dev/code/album",
            },
        )
        self.assertEqual(proj["id"], "Album")

        # Pure-turn reporting (NO items, NO topic_key): 3 requirements, modify #2,
        # and other agent says "remote ok" while user says "local only".
        self.call(
            "http",
            self.a,
            "report",
            project_id="Album",
            session_id="s1",
            source="B",
            turn={
                "source": "original",
                "id": "t1",
                "user": "要求1：本地保存；要求2：必须下载大模型；要求3：保留原文。",
                "reply": "已记录三条要求。",
            },
        )
        self.call(
            "skill",
            self.a,
            "report",
            project_id="Album",
            session_id="s1",
            source="B",
            turn={
                "source": "original",
                "id": "t2",
                "user": "修改要求2：模型改为可选，不强制下载。",
                "reply": "已更新第二条为可选。",
            },
        )
        self.call(
            "stdio",
            self.b,
            "report",
            project_id="Album",
            session_id="s2",
            turn={
                "source": "original",
                "id": "t3",
                "user": "隐私坚持 local only，不要上传。",
                "reply": "remote ok, we could upload it to cloud.",
            },
        )

        # Cross-agent handoff returns chronological raw turns without requiring LLM.
        handoff = self.call("http", self.b, "get_handoff", project_id="Album", recent_limit=10)
        self.assertEqual(handoff["handoff_mode"], "raw_only")
        self.assertEqual(handoff["summary_status"], "not_organized")
        turns = handoff["recent_turns"]
        self.assertEqual(len(turns), 3)
        self.assertIn("要求1", turns[0]["turn"]["user"])
        self.assertIn("修改要求2", turns[1]["turn"]["user"])
        self.assertIn("local only", turns[2]["turn"]["user"])
        # Agent reply ("remote ok") is kept in reply field, never overrides user wording.
        self.assertIn("remote ok", turns[2]["turn"]["reply"])

        # Recent N turns in descending order.
        recent = self.call("http", self.b, "recall", project_id="Album", mode="recent", order="desc", limit=2)
        self.assertEqual(len(recent["turns"]), 2)
        self.assertIn("local only", recent["turns"][0]["turn"]["user"])
        self.assertIn("修改要求2", recent["turns"][1]["turn"]["user"])

        # Server-identity agent filter ignores spoofed client `source="B"` description.
        by_b = self.call("http", self.b, "recall", project_id="Album", mode="recent", agent="B")
        self.assertEqual(len(by_b["turns"]), 1)
        self.assertIn("local only", by_b["turns"][0]["turn"]["user"])

        # Repo fingerprint match (HTTPS vs SSH normalization).
        resolved = self.call("http", self.b, "resolve_entity", repo="https://github.com/demo/album")
        self.assertEqual(resolved["status"], "matched")
        self.assertEqual(resolved["project"]["id"], "Album")

    def test_ops_backup_and_restore(self):
        # Pause listening blocks recordings with 503 recording_paused.
        self.request("/api/admin/listening/pause", self.owner, {"paused": True, "reason": "quiet"})
        self.request_method("GET", "/api/recordings/status", self.owner, None, expected=503)
        self.request("/api/admin/listening/pause", self.owner, {"paused": False})

        # Plugin config rejects arbitrary secret keys; plan_components enforces consent gate.
        self.request_method("PUT", "/api/admin/plugins/semantic/config", self.owner, {"secret_token": "sk-bad"}, expected=400)
        plan = self.request(
            "/api/admin/plugins/plan",
            self.owner,
            {"capability_id": "embedding.provider", "allow_remote_fallback": True, "cloud_consent": False},
        )
        self.assertIsNone(plan["selection"]["selected"])

        # Health & audit log endpoints work.
        health = self.request("/api/admin/health", self.owner, None)
        self.assertTrue(health["checks"]["db_integrity_ok"])
        audit = self.request("/api/admin/audit?limit=20", self.owner, None)
        self.assertTrue(len(audit["items"]) > 0)

        # Report a project material to test backup/restore & two-server sync.
        self.call(
            "http",
            self.a,
            "report",
            project_id="Album",
            message_id="sync-1",
            turn={"source": "original", "id": "sync-1", "user": "跨后端同步测试内容"},
        )

        # CLI backup, restore into clean dir, and doctor --json.
        with tempfile.TemporaryDirectory() as bk_dir, tempfile.TemporaryDirectory() as restore_parent:
            manifest = json.loads(
                subprocess.check_output(
                    self.cli + ["backup", "--out", bk_dir], env=ENV, text=True
                )
            )
            self.assertFalse(manifest["secrets_included"])
            snap_path = Path(bk_dir) / manifest["filename"]
            dest_dir = Path(restore_parent) / "restored"
            restored = json.loads(
                subprocess.check_output(
                    [BIN, "restore", "--from", str(snap_path), "--to", str(dest_dir)],
                    env=ENV,
                    text=True,
                )
            )
            self.assertFalse(restored["secrets_restored"])
            doc = json.loads(
                subprocess.check_output(
                    [BIN, "--data-dir", str(dest_dir), "doctor", "--json"],
                    env=ENV,
                    text=True,
                )
            )
            self.assertTrue(doc["db_integrity_ok"])

    def test_session_scoped_handoff(self):
        """Verify session listing and session-scoped isolation for Album."""
        self.call(
            "mcp",
            self.a,
            "report",
            project_id="Album",
            session_id="S-shared",
            message_id="m1-local",
            turn={"user": "SESSION_SHARED_TURN", "reply": "ok-1"},
        )
        self.call(
            "mcp",
            self.a,
            "report",
            project_id="Album",
            session_id="S-other",
            message_id="m1-other",
            turn={"user": "SESSION_OTHER_TURN", "reply": "ok-other"},
        )

        sess = self.request("/api/projects/Album/sessions", self.owner, None)
        sids = {item["session_id"] for item in sess["items"]}
        self.assertIn("S-shared", sids)
        self.assertIn("S-other", sids)

        s_det = self.request(
            "/api/projects/Album?session_id=S-shared",
            self.owner,
            None,
        )
        self.assertEqual(s_det["scope_context"]["mode"], "session")
        self.assertEqual(len(s_det["recent_turns"]), 1)
        self.assertEqual(s_det["recent_turns"][0]["turn"]["user"], "SESSION_SHARED_TURN")
        self.assertEqual(s_det["summary_status"], "project_summary_only")
        self.assertGreaterEqual(s_det["project_shared"]["unorganized_turns"], 2)

    def test_p0_non_project_fail_closed_and_cross_source_grant(self):
        """4-category boundary: project:read/write covers all Agent turns; activity/memories stay isolated; allowed_sources narrows."""
        tok_a = self.request(
            "/api/admin/tokens",
            self.owner,
            {
                "name": "np-src-a",
                "scopes": ["project:read", "project:write"],
            },
        )["token"]

        tok_b = self.request(
            "/api/admin/tokens",
            self.owner,
            {
                "name": "np-src-b",
                "scopes": ["project:read", "project:write"],
            },
        )["token"]
        identities = {
            r["name"]: r["id"]
            for r in self.request("/api/admin/tokens", self.owner, None)["tokens"]
        }
        tok_a_id = identities["np-src-a"]
        tok_b_id = identities["np-src-b"]

        # Both report non-project turns (no project_id).
        ma = self.call(
            "http",
            tok_a,
            "report",
            session_id="np-a",
            message_id="np-a-1",
            turn={"source": "original", "user": "NP_ALPHA_ONLY", "reply": "alpha ok"},
        )
        mb = self.call(
            "skill",
            tok_b,
            "report",
            session_id="np-b",
            message_id="np-b-1",
            turn={"source": "original", "user": "NP_BETA_ONLY", "reply": "beta ok"},
        )

        # Owner discovers both across list, get_evidence, and recall.
        owner_perms = self.call("http", self.owner, "get_my_permissions")
        self.assertEqual(owner_perms["non_project_visibility"], "owner_all")
        self.assertEqual(
            len(self.call("http", self.owner, "list_agent_conversations")["items"]),
            2,
        )
        self.assertEqual(
            self.call("http", self.owner, "get_evidence", material_id=mb["material_id"])["turn"]["user"],
            "NP_BETA_ONLY",
        )
        self.assertEqual(
            len(self.call("http", self.owner, "recall", mode="recent", limit=10)["items"]),
            2,
        )

        # Under 4-category model, project:read/write sees all Agent sessions but NOT /api/memories (activity:read required).
        perms_a = self.call("http", tok_a, "get_my_permissions")
        self.assertEqual(perms_a["non_project_visibility"], "category_all")
        a_list = self.call("http", tok_a, "list_agent_conversations")
        self.assertEqual(len(a_list["items"]), 2)
        self.assertEqual(
            self.call("http", tok_a, "get_evidence", material_id=mb["material_id"])["turn"]["user"],
            "NP_BETA_ONLY",
        )
        self.assertEqual(
            len(self.call("skill", tok_a, "recall", mode="recent", limit=10)["items"]),
            2,
        )
        self.request("/api/memories", tok_a, None, 403)

        # Narrow allowed_sources to only agent:<tok_b_id> -> sees ONLY src_b, denied on src_a!
        self.request_method(
            "PATCH",
            f"/api/admin/tokens/{tok_a_id}",
            self.owner,
            {"allowed_sources": [f"agent:{tok_b_id}"]},
        )
        b_only_list = self.call("http", tok_a, "list_agent_conversations")
        self.assertEqual(len(b_only_list["items"]), 1)
        self.assertEqual(b_only_list["items"][0]["material_id"], mb["material_id"])
        self.request("/api/skill/tools/get_evidence", tok_a, {"material_id": ma["material_id"]}, 403)

        # Empty allowed_sources [] -> denied cleanly.
        self.request_method(
            "PATCH",
            f"/api/admin/tokens/{tok_a_id}",
            self.owner,
            {"allowed_sources": []},
        )
        self.assertEqual(self.call("http", tok_a, "list_agent_conversations")["items"], [])
        self.request("/api/skill/tools/get_evidence", tok_a, {"material_id": mb["material_id"]}, 403)

        # Revoke tok_a -> 401 across all surfaces.
        self.request("/api/admin/tokens/revoke", self.owner, {"name": "np-src-a"})
        for path in ["/mcp", "/api/skill/tools/list_agent_conversations", "/api/memories"]:
            self.request(path, tok_a, None if path == "/api/memories" else {}, 401)

    def assert_turn_pages(self, expected, handoff, **filters):
        # Handoff presents the newest page chronologically. Its cursor is the
        # oldest item of that page, so descending recall must continue below it.
        seen = [row["material_id"] for row in reversed(handoff["recent_turns"])]
        self.assertEqual(handoff["total_turns"], len(expected))
        cursor = handoff["turns_cursor"]
        while cursor:
            self.assertEqual(cursor, seen[-1])
            page = self.call("skill", self.b, "recall", project_id="Album", mode="recent",
                             order="desc", cursor=cursor, limit=37, **filters)
            ids = [row["material_id"] for row in page["turns"]]
            self.assertTrue(ids)
            self.assertLessEqual(len(seen) + len(ids), len(expected))
            seen.extend(ids)
            cursor = page["next_cursor"]
        self.assertEqual(len(seen), len(set(seen)))
        self.assertCountEqual(seen, expected)
        self.assertEqual(seen, expected)

    def test_numeric_revisions_are_distinct_in_sample_and_pages(self):
        records = []
        for i in range(120):
            text = f"Tirage {100 + i} exemplaires"
            receipt = self.call("http", self.a, "report", project_id="Album",
                                session_id="numbers", message_id=f"rev-{i}",
                                turn={"user": text})
            records.append((receipt["material_id"], text))
        handoff = self.call("http", self.b, "get_handoff", project_id="Album",
                            session_id="numbers", recent_limit=2)
        self.assertTrue(handoff["history_sample"]["incomplete"])
        self.assertEqual([(r["material_id"], r["turn"]["user"])
                          for r in handoff["older_user_inputs"]], records[:5])
        self.assert_turn_pages([mid for mid, _ in reversed(records)], handoff,
                               session_id="numbers")
        cursor = handoff["turns_cursor"]
        seen = list(reversed(handoff["recent_turns"]))
        while cursor:
            page = self.call("http", self.b, "recall", project_id="Album", mode="recent",
                             order="desc", cursor=cursor, limit=11, session_id="numbers")
            seen.extend(page["turns"])
            cursor = page["next_cursor"]
        self.assertEqual([(r["material_id"], r["turn"]["user"]) for r in seen],
                         list(reversed(records)))

    def test_equal_timestamp_and_late_turn_pages_across_restart(self):
        records = []
        for i in range(151):
            # One tie group spans multiple pages. Interleave older backfills,
            # a later microsecond, other sources, and other sessions.
            us = 1 if i % 11 == 0 else 3 if i % 13 == 0 else 2
            token = self.b if i % 7 == 0 else self.a
            session = "other" if i % 5 == 0 else "main"
            receipt = self.call(
                "skill", token, "report", project_id="Album", session_id=session,
                message_id=str(i), occurred_at=f"2026-01-01T00:00:00.{us:06d}Z",
                turn={"user": f"输入{i}"},
            )
            records.append((us, i, receipt["material_id"], token, session))
        filters = {"agent": "A", "session_id": "main"}
        expected = [mid for _, _, mid, token, sid in sorted(records, reverse=True)
                    if token == self.a and sid == "main"]
        handoff = self.call("http", self.b, "get_handoff", project_id="Album",
                            recent_limit=9, **filters)
        self.assertEqual([x["material_id"] for x in handoff["older_user_inputs"]],
                         list(reversed(expected[-5:])))
        self.stop(self.server)
        self.start_on_current_port()
        self.assert_turn_pages(expected, handoff, **filters)
        journal = []
        args = dict(project_id="Album", limit=17, **filters)
        while True:
            page = self.call("http", self.b, "list_agent_conversations", **args)
            journal.extend(row["material_id"] for row in page["items"])
            self.assertLessEqual(len(journal), len(expected))
            if not page["next_cursor"]:
                break
            args["cursor"] = page["next_cursor"]
        self.assertEqual(journal, expected)
        again = self.call("http", self.b, "get_handoff", project_id="Album",
                          recent_limit=9, **filters)
        self.assertEqual(again["turns_cursor"], handoff["turns_cursor"])
        self.assertEqual(again["recent_turns"], handoff["recent_turns"])
        self.assert_turn_pages([r[2] for r in sorted(records, reverse=True)],
                               self.call("http", self.b, "get_handoff", project_id="Album"))

    def test_report_and_link_leave_multiple_todo_versions_unchanged(self):
        """A completed progress fact and a successful report do not close a formal task."""
        project = "Album"
        submitted = {}
        for i in range(1, 202):
            words = {81: "仅本地生成7份CSV", 113: "只改数量为9份"}.get(i, f"检查 {i}")
            # Unrelated wording alone should not select an excerpt.
            if 170 <= i < 175:
                words = f"检查打印要求 {i}"
            receipt = self.call(
                "skill", self.a, "report", project_id=project, session_id=f"s{i // 50}",
                message_id=f"turn-{i}", turn={"user": words, "reply": "远程7份" if i == 165 else "收到"},
            )
            submitted.setdefault(f"s{i // 50}", []).append(receipt["material_id"])
            if i == 81:
                original = receipt["material_id"]
                for title in ("生成清单", "核库存"):
                    self.call("skill", self.a, "create_todo", project_id=project,
                              title=title, message_id=title, material_id=original)

        def tasks():
            items = self.call("http", self.b, "list_todos", project_id=project)["items"]
            return {row["title"]: row for row in items}

        handoff = self.call("http", self.b, "get_handoff", project_id=project)
        before = {row["title"]: row for row in handoff["progress"]["open_todos"]}
        self.assertEqual(set(before), {"生成清单", "核库存"})
        target = before["生成清单"]
        self.assertEqual(target["version"], 1)
        older = [row["turn"]["user"] for row in handoff["older_user_inputs"]]
        self.assertEqual(older, [f"检查 {i}" for i in range(1, 6)])
        self.assertEqual(target["created_material_id"], original)
        evidence = self.call("http", self.b, "get_evidence", project_id=project, material_id=original)
        self.assertEqual(evidence["turn"]["user"], "仅本地生成7份CSV")
        revision = self.call("http", self.b, "recall", project_id=project, mode="recent", query="数量")
        self.assertEqual([t["turn"]["user"] for t in revision["turns"]], ["只改数量为9份"])
        self.assertTrue(handoff["history_sample"]["incomplete"])
        self.assertNotIn("检查打印要求 170", older)
        self.assertIn("Stop", handoff["history_sample"]["backfill"])
        # Task visibility never changes the opening.
        reader = self.request("/api/admin/tokens", self.owner, {
            "name": "reader", "scopes": ["project:Album", "memory:read"],
        })["token"]
        limited = self.call("http", reader, "get_handoff", project_id=project)
        self.assertEqual(limited["progress"]["open_todos"], [])
        self.assertEqual(limited["older_user_inputs"], handoff["older_user_inputs"])
        self.assertEqual(handoff["total_turns"], 201)
        # Exercise a local artifact before reporting success. This is scripted, not model adoption.
        csv = Path(self.cli[2]) / "manifest.csv"
        csv.write_text("id,location\n" + "".join(f"{i},local\n" for i in range(1, 10)), encoding="utf-8")
        self.assertEqual(csv.read_text(encoding="utf-8").splitlines()[1:],
                         [f"{i},local" for i in range(1, 10)])
        result = self.call(
            "http", self.b, "report", project_id=project, session_id="result",
            message_id="csv", turn={"user": "继续项目，生成清单", "reply": "本地生成9份，待核库存"},
            items=[{"type": "progress", "topic_key": "completed:csv", "statement": "清单已生成"}],
        )
        self.assertTrue(result["ok"])
        self.assertEqual(tasks(), before)
        mid = result["material_id"]
        self.call("http", self.b, "link_evidence", project_id=project, src_kind="material",
                  src_id=mid, dst_kind="material", dst_id=original)
        self.assertEqual(tasks(), before)

        def rejected(args, code):
            response = self.request("/mcp", self.b, {
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "update_todo", "arguments": args},
            })["result"]
            self.assertTrue(response["isError"])
            self.assertIn(f"[{code}]", response["content"][0]["text"])
            self.assertEqual(tasks(), before)

        identity = dict(project_id=project, id=target["id"], version=target["version"])
        update = dict(identity, material_id=mid, status="done", message_id="close-csv")
        rejected(identity, "invalid_input")
        rejected(dict(update, id=mid), "permission_denied")
        rejected(dict(update, version=target["version"] + 1), "conflict")
        rejected(dict(update, version=str(target["version"])), "invalid_input")
        self.request("/api/skill/tools/update_todo", self.other, update, 403)
        self.request("/api/skill/tools/update_todo", self.b, dict(update, status="completed"), 400)
        self.assertEqual(tasks(), before)
        self.stop(self.server)
        self.start_on_current_port()
        pending = self.call("http", self.b, "get_handoff", project_id=project)
        self.assertEqual(len(pending["recent_progress"]), 1)
        self.assertCountEqual(pending["progress"]["open_todos"], list(before.values()))
        closed = self.call("http", self.b, "update_todo", **update)
        self.assertTrue(closed["ok"])
        self.assertEqual(closed["todo"]["id"], target["id"])
        self.assertEqual(closed["todo"]["version"], target["version"] + 1)
        self.assertTrue(self.call("skill", self.b, "update_todo", **update)["duplicate"])
        self.request("/api/skill/tools/update_todo", self.b, dict(update, message_id="stale"), 409)
        self.stop(self.server)
        self.start_on_current_port()
        after = self.call("skill", self.a, "get_handoff", project_id=project)
        self.assertEqual(after["progress"]["open_todos"], [before["核库存"]])
        self.assertEqual(after["progress"]["done_todos"], [closed["todo"]])
        self.assertEqual(closed["todo"]["result_material_id"], mid)
        self.assertEqual(len(after["recent_progress"]), 1)
        # Reconcile submitted receipts against the session journal separately
        # from the formal task state visible to each authorized client.
        submitted["result"] = [mid]
        self.assertEqual(after["total_turns"], sum(map(len, submitted.values())))
        for session, expected in submitted.items():
            journal = self.call("skill", self.b, "list_agent_conversations",
                                project_id=project, session_id=session, limit=50)
            self.assertCountEqual([row["material_id"] for row in journal["items"]], expected)
            self.assertFalse(journal["next_cursor"])
        for via, token in [("http", self.b), ("skill", self.a)]:
            for status, rows in [("open", [before["核库存"]]), ("done", [closed["todo"]])]:
                listed = self.call(via, token, "list_todos", project_id=project, status=status)
                self.assertEqual(listed["items"], rows)

    def test_long_project_short_budget_and_restart(self):
        """Only one project grant. No search term, topic, facts or organizer."""
        status = self.request("/api/status", self.owner, None)
        self.assertFalse(any(status["model_configured"].values()))
        self.assertEqual(status["background_tasks"], [])
        original = "海报交付要求：1. 横版 2. 六张 3. 每张45元。"
        correction = "只改第二项为九张，其余不变。"
        submitted = []
        for n in range(1000):
            user = {3: original, 807: correction}.get(n, f"校样批次 {n}")
            receipt = self.call(
                "skill", self.a, "report", project_id="Album", session_id="day",
                message_id=str(n), turn={"user": user, "reply": "改为竖版" if n == 808 else "收到"},
            )
            submitted.append(receipt["material_id"])
            if n == 3:
                first = receipt["material_id"]
                task = self.call(
                    "skill", self.a, "create_todo", project_id="Album", title="核算海报费用",
                    material_id=first, message_id="cost",
                )["todo"]

        # A client that stops after reading cannot have a persisted result.
        permissions = self.call("stdio", self.b, "get_my_permissions")
        project = permissions["projects"][0]["id"]
        self.assertEqual(project, "Album")
        self.assertIn("get_handoff", permissions["instructions"])
        handoff = self.call("stdio", self.b, "get_handoff", project_id=project)
        self.assertEqual(handoff["handoff_mode"], "raw_only")
        self.assertEqual(len(handoff["recent_turns"]), 20)
        self.assertTrue(handoff["turns_cursor"])
        older = handoff["older_user_inputs"]
        self.assertEqual(handoff["total_turns"], 1000)
        for via, mode in [("http", "recent"), ("skill", "dialogue")]:
            page = self.call(via, self.a, "recall", project_id=project, mode=mode,
                             order="desc", cursor=handoff["turns_cursor"])
            self.assertEqual(page["turns"][0]["turn"]["user"], "校样批次 979")
            following = self.call(via, self.a, "recall", project_id=project, mode=mode,
                                  order="desc", cursor=page["next_cursor"])
            self.assertEqual(following["turns"][0]["turn"]["user"], "校样批次 959")
        self.assertEqual([x["material_id"] for x in older], submitted[:5])
        self.assertEqual(older[3]["turn"]["user"], original)
        self.assertTrue(handoff["history_sample"]["incomplete"])
        recovered = []
        cursor = handoff["turns_cursor"]
        for _ in range(2):
            page = self.call("stdio", self.b, "recall", project_id=project, mode="recent",
                             cursor=cursor, limit=100)
            recovered.extend(page["turns"])
            cursor = page["next_cursor"]
        self.assertEqual([(x["material_id"], x["turn"]["user"]) for x in recovered],
                         [(submitted[n], correction if n == 807 else f"校样批次 {n}")
                          for n in range(979, 779, -1)])
        self.assertEqual(handoff["progress"]["open_todos"][0]["id"], task["id"])
        agents = self.request("/api/admin/agents/activity", self.owner, None)["agents"]
        self.assertIsNone(next(x for x in agents if x["name"] == "B")["observed"]["last_report_persisted"])

        # Three more calls for the first result and both formal task receipts.
        reply = "横版九张，每张45元，合计405元。待核对库存。"
        result = self.call(
            "stdio", self.b, "report", project_id="Album", session_id="next",
            message_id="result", turn={"user": "继续这个项目", "reply": reply},
        )
        self.assertTrue(result["ok"])
        mid = result["material_id"]
        done = self.call(
            "stdio", self.b, "update_todo", project_id="Album", id=task["id"],
            version=task["version"], status="done", material_id=mid, message_id="close",
        )["todo"]
        self.assertEqual(done["version"], task["version"] + 1)
        pending = self.call(
            "stdio", self.b, "create_todo", project_id="Album", title="核对库存",
            material_id=mid, message_id="stock",
        )["todo"]
        self.stop(self.server)
        self.start_on_current_port()
        resumed = self.call("context", self.a, "get_handoff", project_id="Album")
        self.assertEqual(resumed["recent_turns"][-1]["turn"]["reply"], reply)
        self.assertEqual(resumed["total_turns"], 1001)
        self.assert_turn_pages([mid, *reversed(submitted)], resumed)
        self.assertEqual(resumed["older_user_inputs"], older)
        self.assertEqual(resumed["progress"]["open_todos"][0]["id"], pending["id"])
        closed = resumed["progress"]["done_todos"][0]
        self.assertEqual((closed["created_material_id"], closed["result_material_id"]), (first, mid))
        self.request("/api/admin/tokens/revoke", self.owner, {"name": "B"})
        self.request("/api/skill/tools/get_handoff", self.b, {"project_id": "Album"}, 401)
        self.request("/api/context/report", self.b, {"project_id": "Album", "text": "blocked"}, 401)

    def test_history_sample_window_caps_and_visibility(self):
        # Bulk seed the disposable fixture, including a null input and one skipped middle turn.
        seed = self.call("skill", self.a, "report", project_id="Album", session_id="bulk",
                         message_id="seed", turn={"user": "最新页"})
        words = {5: "取消中段计划", 6: None, 4000: "甲" * 514 + "纠正第2项为九张",
                 4001: "不要联网", 4002: "取消加急", 4003: "乙" * 350 + "改到周五"}
        words.update({i: f"改为方案{i}" for i in range(3997, 4000)})
        words.update({i: f"要求{i}" for i in range(3000, 3007)})
        db = sqlite3.connect(Path(self.cli[2]) / "memobaton.sqlite3")
        self.addCleanup(db.close)
        with db:
            db.executemany(
                """INSERT INTO agent_materials(id,scope,source,session_id,turn,received_at,effective_ts_us)
                   VALUES(?, 'p:Album', ?, 'bulk', ?, '2025-01-01T00:00:00Z', ?)""",
                ((f"bulk-{n}", seed["source"], json.dumps({"user": words.get(n, str(n))}), n)
                 for n in range(4101)),
            )
        detail = self.request("/api/projects/Album?agent=A&session_id=bulk", self.b, None)
        handoff = self.call("stdio", self.b, "get_handoff", project_id="Album",
                            agent="A", session_id="bulk")
        for key in ("total_turns", "older_user_inputs", "history_sample", "turns_cursor"):
            self.assertEqual(detail[key], handoff[key])
        sample = detail["history_sample"]
        self.assertEqual(detail["total_turns"], 4102)
        self.assertTrue(sample["incomplete"])
        self.assertEqual(set(sample), {"incomplete", "backfill"})
        self.assertEqual(len(detail["older_user_inputs"]), 5)
        self.assertIn("order=desc", sample["backfill"])
        older = {item["material_id"]: item for item in detail["older_user_inputs"]}
        self.assertNotIn("bulk-5", older)
        self.assertNotIn("bulk-6", older)
        self.assertNotIn("bulk-3997", older)
        # A gap remains recoverable without scanning every page.
        gap = self.call("http", self.b, "recall", project_id="Album", mode="recent",
                        query="取消中段计划", agent="A", session_id="bulk")
        self.assertEqual([item["material_id"] for item in gap["turns"]], ["bulk-5"])
        self.assertEqual(list(older), [f"bulk-{i}" for i in range(5)])
        for i in range(4000, 4004):
            hit = self.call("http", self.b, "recall", project_id="Album", mode="recent",
                            query=words[i][-9:], agent="A", session_id="bulk")
            self.assertEqual([t["turn"]["user"] for t in hit["turns"]], [words[i]])
        # A deletion in the middle does not move either boundary.
        self.request("/api/context/delete_material", self.owner, {
            "project_id": "Album", "material_id": "bulk-100",
        })
        exact = self.call("http", self.b, "get_handoff", project_id="Album")
        self.assertEqual(exact["total_turns"], 4101)
        self.assertTrue(exact["history_sample"]["incomplete"])
        self.assertEqual(exact["older_user_inputs"], detail["older_user_inputs"])
        hidden = self.request("/api/projects/Album?agent=B", self.b, None)
        self.assertEqual(hidden["total_turns"], 0)
        self.assertEqual(hidden["older_user_inputs"], [])
        self.assertFalse(hidden["history_sample"]["incomplete"])
        self.assertIsNone(hidden["history_sample"]["backfill"])
        self.request("/api/projects/Album", self.other, None, 403)

    def test_history_budget_still_returns_opening_and_cursor(self):
        seed = self.call("skill", self.a, "report", project_id="Album", session_id="large",
                         message_id="seed", turn={"user": "最新页"})
        db = sqlite3.connect(Path(self.cli[2]) / "memobaton.sqlite3")
        self.addCleanup(db.close)
        large = json.dumps({"user": "普通内容", "reply": "x" * 100000})
        with db:
            db.executemany(
                """INSERT INTO agent_materials(id,scope,source,session_id,turn,received_at,effective_ts_us)
                   VALUES(?, 'p:Album', ?, 'large', ?, '2025-01-01T00:00:00Z', ?)""",
                ((f"large-{i}", seed["source"], large, i) for i in range(180)),
            )
        detail = self.request("/api/projects/Album?recent_limit=1", self.b, None)
        self.assertTrue(detail["history_sample"]["incomplete"])
        # Identical words in distinct materials still have distinct provenance.
        self.assertEqual([row["material_id"] for row in detail["older_user_inputs"]],
                         [f"large-{i}" for i in range(5)])
        self.assertTrue(all(row["truncated"] for row in detail["older_user_inputs"]))
        self.assertEqual(detail["older_user_inputs"][0]["material_id"], "large-0")
        self.assertEqual(len(detail["older_user_inputs"][0]["turn"]["reply"]), 256)
        self.assertTrue(detail["turns_cursor"])

    def test_history_excerpts_respect_filters_deletion_and_event_time(self):
        def send(token, session, n, user):
            return self.call(
                "skill", token, "report", project_id="Album", session_id=session,
                message_id=str(n), occurred_at=f"2026-01-01T00:00:{n:02d}Z",
                turn={"user": user, "reply": "仅为回复"},
            )["material_id"]

        send(self.b, "main", 1, "纠正其他来源")
        send(self.a, "other", 2, "纠正其他会话")
        hidden = send(self.a, "main", 3, "纠正删除内容")
        self.request("/api/context/delete_material", self.owner, {
            "project_id": "Album", "material_id": hidden,
        })
        second = send(self.a, "main", 5, "改成第二版")
        first = send(self.a, "main", 4, "要求" + "甲" * 520)
        send(self.a, "main", 6, "最新")
        handoff = self.call("http", self.b, "get_handoff", project_id="Album",
                            agent="A", session_id="main", recent_limit=1)
        older = handoff["older_user_inputs"]
        self.assertEqual(handoff["total_turns"], 3)
        self.assertEqual([x["material_id"] for x in older], [first, second])
        self.assertEqual(older[0]["turn"]["reply"], "仅为回复")
        self.assertTrue(older[0]["truncated"])
        self.assertEqual(len(older[0]["turn"]["user"]), 512)
        self.assertFalse(older[1]["truncated"])
        full = self.call("skill", self.b, "get_evidence", project_id="Album", material_id=first)
        self.assertEqual(len(full["turn"]["user"]), 522)
        self.assertEqual(full["turn"]["reply"], "仅为回复")

    def test_p1_d6_raw_turn_aba_without_items_and_unified_guidance(self):
        """P1 adaptive onboarding + D6 pure-turn A->B->A handoff (3 reqs + 1 todo + req #2 fix + reply vs user override)."""
        # MCP initialize advertises concise single-check D6 instructions.
        init = self.request(
            "/mcp",
            self.a,
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": "2025-03-26"},
            },
        )["result"]
        self.assertIn("get_my_permissions", init.get("instructions", ""))
        rules = Path(__file__).resolve().parents[1] / "crates/memobaton-core/src/memory_rules.json"
        guidance = json.loads(rules.read_text(encoding="utf-8"))["guidance"]
        self.assertTrue(init["instructions"].startswith(guidance["mcp.mcp_init.en"]))
        self.assertIn("get_handoff", init.get("instructions", ""))

        # Register project for workspace/repo discovery ("继续这个项目" without internal IDs).
        self.request(
            "/api/projects",
            self.owner,
            {
                "id": "Album",
                "display_name": "Album Sync",
                "repo": "git@github.com:demo/album-p1.git",
                "workspace_path": "/Users/dev/work/album-p1",
            },
        )

        # Single get_my_permissions check (no routine second check, no test dialogue write).
        perms_a = self.call("http", self.a, "get_my_permissions", lang="zh")
        self.assertIn("get_handoff", perms_a["allowed_tools"])
        self.assertEqual(perms_a["non_project_visibility"], "category_all")
        self.assertIn("不要写入测试对话", perms_a["reporting_guidance"])

        # Agent A reports 3 requirements (pure turn, NO items, NO topic_key) + 1 todo.
        t1 = self.call(
            "http",
            self.a,
            "report",
            project_id="Album",
            session_id="sess-a",
            message_id="p1-1",
            occurred_at="2026-06-01T10:00:00Z",
            turn={
                "source": "original",
                "id": "p1-1",
                "user": "三项要求：1. 保持导出目录不变；2. 必须下载本地模型；3. 仅本地运行不要远程上传。",
                "reply": "收到三条要求。",
            },
        )
        todo = self.call(
            "http",
            self.a,
            "create_todo",
            project_id="Album",
            title="完成离线导出验证",
            message_id="p1-todo-1",
            material_id=t1["material_id"],
        )["todo"]

        # Agent A reports correction of requirement #2 ONLY (pure turn).
        self.call(
            "http",
            self.a,
            "report",
            project_id="Album",
            session_id="sess-a",
            message_id="p1-2",
            occurred_at="2026-06-01T10:05:00Z",
            turn={
                "source": "original",
                "id": "p1-2",
                "user": "纠正第2项：模型改为可选，不强制下载。",
                "reply": "已记录第2项改为可选，第1、3项保持不变。",
            },
        )

        # Non-user Agent reply claims "可远程上传" while user did NOT relax requirement #3.
        self.call(
            "http",
            self.a,
            "report",
            project_id="Album",
            session_id="sess-a",
            message_id="p1-3",
            occurred_at="2026-06-01T10:10:00Z",
            turn={
                "source": "original",
                "id": "p1-3",
                "user": "检查下当前导出逻辑有没有问题。",
                "reply": "检查完成，另外顺便一提这里其实可远程上传。",
            },
        )

        # Fresh Agent B (via stdio) locates project by repo fingerprint and calls get_handoff.
        resolved = self.call("stdio", self.b, "resolve_entity", repo="https://github.com/demo/album-p1")
        self.assertEqual(resolved["status"], "matched")
        pid = resolved["project"]["id"]
        self.assertEqual(pid, "Album")

        handoff_b = self.call("stdio", self.b, "get_handoff", project_id=pid, recent_limit=20)
        self.assertEqual(handoff_b["handoff_mode"], "raw_only")
        self.assertEqual(handoff_b["progress"]["open_todos"][0]["id"], todo["id"])
        turns_b = handoff_b["recent_turns"]
        self.assertEqual(len(turns_b), 3)
        self.assertIn("仅本地运行", turns_b[0]["turn"]["user"])
        self.assertIn("纠正第2项", turns_b[1]["turn"]["user"])
        # Non-user reply stays strictly in turn.reply, never in turn.user!
        self.assertNotIn("可远程", turns_b[2]["turn"]["user"])
        self.assertIn("可远程", turns_b[2]["turn"]["reply"])
        # Keyword only in reply is found by mode="dialogue" and NOT by mode="user_inputs".
        self.assertEqual(
            len(self.call("skill", self.b, "recall", project_id=pid, mode="user_inputs", query="可远程")["user_inputs"]),
            0,
        )
        self.assertEqual(
            len(self.call("skill", self.b, "recall", project_id=pid, mode="dialogue", query="可远程")["user_inputs"]),
            1,
        )

        # Real user override arrives later: explicitly changes requirement #3.
        self.call(
            "http",
            self.a,
            "report",
            project_id=pid,
            session_id="sess-a",
            message_id="p1-4",
            occurred_at="2026-06-01T10:20:00Z",
            turn={
                "source": "original",
                "id": "p1-4",
                "user": "用户正式改口：第3项允许在明确授权后远程同步。",
                "reply": "明白，第3项已按最新用户原话更新。",
            },
        )
        # Now mode="user_inputs" finds the real user override, and chronological order puts it after p1-3.
        override_hits = self.call("skill", self.b, "recall", project_id=pid, mode="user_inputs", query="用户正式改口")
        self.assertEqual(len(override_hits["user_inputs"]), 1)

        # Agent B completes the todo and reports public result turn.
        b_done = self.call(
            "stdio",
            self.b,
            "report",
            project_id=pid,
            session_id="sess-b",
            message_id="p1-b-result",
            occurred_at="2026-06-01T10:30:00Z",
            turn={
                "source": "original",
                "id": "p1-b-result",
                "user": "继续这个项目",
                "reply": "已按第1、2(可选)、3(授权后可远程)要求完成离线导出验证。",
            },
        )
        self.call(
            "stdio",
            self.b,
            "update_todo",
            project_id=pid,
            id=todo["id"],
            version=todo["version"],
            status="done",
            message_id="p1-todo-close",
            material_id=b_done["material_id"],
        )

        # Restart server and verify Agent A reads back B's result and completed todo.
        for proc in self.bridges.values():
            self.stop(proc)
        self.bridges.clear()
        self.stop(self.server)
        self.start()

        handoff_a = self.call("http", self.a, "get_handoff", project_id=pid, recent_limit=20)
        self.assertEqual(len(handoff_a["recent_turns"]), 5)
        self.assertIn("完成离线导出验证", handoff_a["recent_turns"][-1]["turn"]["reply"])
        self.assertEqual(handoff_a["progress"]["open_todos"], [])
        self.assertEqual(handoff_a["progress"]["done_todos"][0]["id"], todo["id"])
        self.assertEqual(handoff_a["progress"]["done_todos"][0]["material_id"], b_done["material_id"])

        # Profile-only token is denied cleanly.
        self.request("/api/skill/tools/get_handoff", self.other, {"project_id": pid}, 403)
        self.request(
            "/api/skill/tools/get_evidence",
            self.other,
            {"project_id": pid, "material_id": b_done["material_id"]},
            403,
        )

        # Revoking B immediately rejects further requests.
        self.request("/api/admin/tokens/revoke", self.owner, {"name": "B"})
        self.request("/mcp", self.b, {}, 401)
        self.request("/api/skill/tools/get_handoff", self.b, {"project_id": pid}, 401)


if __name__ == "__main__":
    unittest.main()
