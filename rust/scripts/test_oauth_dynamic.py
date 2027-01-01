"""Real HTTP on a temporary loopback hub. Never follow OAuth redirects off-host."""

import base64
import hashlib
import http.client
import json
import sqlite3
import unittest
import urllib.parse as url
from pathlib import Path

import test_handoff_transports as transports


class DynamicOAuth(unittest.TestCase):
    base = "https://mcp.example:8443"
    redirects = [f"https://cb{i}.example/oauth" for i in range(8)]
    verifier = "v" * 64

    def setUp(self):
        self.hub = transports.Handoff()
        self.addCleanup(self.hub.doCleanups)
        self.hub.setUp()
        self.owner = self.hub.owner
        self.hub.request("/api/admin/network/advertised", self.owner,
                         {"urls": [self.base, "https://other.example"]})

    def http(self, method, path, status=200, data=None, token=None, form=False, **headers):
        conn = http.client.HTTPConnection("127.0.0.1", self.hub.port, timeout=5)
        try:
            headers.setdefault("Host", url.urlsplit(self.base).netloc)
            if token:
                headers["Authorization"] = "Bearer " + token
            if data is not None:
                headers["Content-Type"] = ("application/x-www-form-urlencoded"
                                           if form else "application/json")
                data = url.urlencode(data) if form else json.dumps(data)
            conn.request(method, path, data, headers)
            response = conn.getresponse()
            body = response.read()
            self.assertEqual(response.status, status, (method, path.split("?")[0]))
            self.assertIsNone(response.getheader("access-control-allow-origin"))
            if status == 303:
                return response.getheader("location")
            if status >= 400:
                return None
            if path == "/oauth-consent":
                self.assertIn("frame-ancestors 'none'", response.getheader("content-security-policy"))
                return body
            return json.loads(body)
        finally:
            conn.close()

    def register(self, status=201, **extra):
        return self.http("POST", "/oauth/register", status,
                         {"client_name": "A", "redirect_uris": self.redirects, **extra})

    def begin(self, client):
        query = dict(client_id=client["client_id"], redirect_uri=self.redirects[-1],
                     state="a&b", resource=self.base + "/mcp", response_type="code",
                     scope="mcp", code_challenge_method="S256",
                     code_challenge=base64.urlsafe_b64encode(
                         hashlib.sha256(self.verifier.encode()).digest()).decode().rstrip("="))
        path = "/oauth/authorize?"
        for bad in [{"redirect_uri": self.redirects[-1] + "/bad"},
                    {"code_challenge_method": "plain"}, {"scope": "admin"},
                    {"resource": "https://other.example/mcp"}]:
            self.http("GET", path + url.urlencode({**query, **bad}), 400)
        location = self.http("GET", path + url.urlencode(query), 303,
                             **{"Sec-Fetch-Site": "cross-site"})
        prefix, handle = location.split("#")
        self.assertEqual(prefix, self.base + "/oauth-consent")
        self.assertRegex(handle, r"^[a-f0-9-]{36}$")
        for changed in [{"state": "else"}, {"redirect_uri": self.redirects[0]},
                        {"code_challenge": "A" * 43}]:
            self.http("GET", path + url.urlencode({**query, **changed}), 400)
        return "/api/admin/oauth/consent/" + handle

    def decide(self, path, action="approve", status=200, **extra):
        return self.http("POST", path, status, {"action": action, **extra}, self.owner,
                         Origin=self.base, **{"X-MemoBaton-Admin": "1"})

    def tokens(self):
        return self.hub.request("/api/admin/tokens", self.owner, None)["tokens"]

    def test_center_agent_access(self):
        hub, owner = self.hub, self.owner
        request = hub.request
        switch = "/api/admin/agents/access"
        context = "/api/context/get_my_permissions"
        paths = ["/api/projects", "/api/todos", "/api/memories"]
        self.assertEqual(request(switch, owner, None), {"enabled": True})
        reader = request("/api/admin/tokens", owner, dict(
            name="reader", scopes=["project:read", "commitments:read", "activity:read", "profile:read"]))["token"]
        admin = request("/api/admin/tokens", owner, dict(
            name="manager", scopes=[], agent_usage="full", client="desktop-console"))["token"]
        for token in (admin, hub.a, reader):
            hub.request_method("POST", switch, token, {"enabled": False}, 403, {"X-MemoBaton-Admin": "1"})
        self.http("POST", switch, 403, {"enabled": False}, owner)
        request("/api/admin/agents/policy", owner, {"zh": "保留出处"})
        rules = request("/api/admin/rules", owner, None)["rules"]
        hub.request_method("PUT", "/api/admin/rules", owner, {
            "expected_version": rules["version"], "patch": {"mcp_guidance": {"zh": "自定义", "en": "Custom"}}
        })
        for via in ("stdio", "http", "skill", "context"):
            self.assertIn("保留出处", hub.call(via, hub.a, "get_my_permissions")["global_instructions"])
        for path in paths:
            request(path, reader, None)
        request("/api/memories", hub.a, None, 403)
        request(context, admin, {})
        request(switch, owner, {"enabled": False})
        request("/api/admin/tokens", owner, dict(name="new", scopes=["memory:read"]), 403)
        request("/api/admin/connections/config", owner, {"client": "codex"}, 403)
        self.assertFalse(request("/api/admin/connections/options", owner, None)["agent_access"])
        request("/api/admin/organize", owner, None)
        request("/api/admin/plugins/capture_http/enable", owner, {})
        for purpose in ("mobile_client", "device_record"):
            link = request("/api/admin/pairing-links", owner, dict(
                purpose=purpose, management=purpose == "mobile_client", base_url=self.base))
            device = request("/api/pair/claim", None, dict(device_name=purpose, secret=link["secret"],
                             expected_instance_id=link["instance_id"], expected_purpose=purpose))["token"]
            if purpose == "device_record":
                self.assertIn("transcript:write", request(context, device, {})["scopes"])
                conn = http.client.HTTPConnection("127.0.0.1", hub.port, timeout=5)
                try:
                    conn.request("POST", "/api/recordings?client=phone", bytes(32000), {
                        "Authorization": "Bearer " + device, "Recording-Id": "a" * 24,
                        "Recorded-At-Ms": "1735689600000", "X-MemoBaton-Instance-Id": link["instance_id"],
                    })
                    self.assertEqual(conn.getresponse().status, 204)
                finally:
                    conn.close()
            if purpose == "mobile_client":
                self.assertEqual(["owner"], request(context, device, {})["scopes"])
                for path in paths:
                    request(path, device, None)
                hub.request_method("POST", switch, device, {"enabled": False}, 200, {"X-MemoBaton-Admin": "1"})
        for token in (admin, hub.a, reader):
            request(context, token, {}, 401)
            for path in paths:
                request(path, token, None, 401)
        for token in (owner, hub.a):
            request("/api/skill/tools", token, None, 403)
            request("/api/skill/call", token, {}, 403)
            request("/mcp", token, {}, 403)
        bridge = hub.bridges[hub.a]
        bridge.stdin.write('{"jsonrpc":"2.0","id":2,"method":"initialize"}\n')
        bridge.stdin.flush()
        self.assertEqual(json.loads(bridge.stdout.readline())["error"]["code"], -32002)
        request("/api/admin/tokens/revoke", owner, {"name": "B"})
        request("/api/admin/plugins/skill_api/disable", owner, {})
        hub.stop(hub.server)
        hub.start_on_current_port()
        self.assertFalse(request(switch, owner, None)["enabled"])
        request(context, hub.a, {}, 401)
        request(context, owner, {})
        request(switch, owner, {"enabled": True})
        self.assertIn("保留出处", hub.call("stdio", hub.a, "get_my_permissions")["global_instructions"])
        self.assertIn("自定义", hub.call("context", hub.a, "get_my_permissions")["global_instructions"])
        self.assertIn("Custom", hub.call("context", hub.a, "get_my_permissions", lang="en")["global_instructions"])
        for path in paths:
            request(path, reader, None)
        request("/api/memories", hub.a, None, 403)
        request(context, admin, {})
        request(context, hub.b, {}, 401)
        self.assertFalse(request("/api/admin/connections/options", owner, None)["skill_http"])
        request("/api/skill/tools", hub.a, None, 404)
        request("/api/admin/plugins/skill_api/enable", owner, {})
        hub.call("skill", hub.a, "get_my_permissions")
        hub.token("new")

    def test_pause_oauth(self):
        switch = "/api/admin/agents/access"
        def set_access(value):
            self.hub.request(switch, self.owner, {"enabled": value})
        client = self.register(token_endpoint_auth_method="none")
        path = self.begin(client)
        self.http("GET", path, token=self.owner)
        set_access(False)
        for endpoint in ("/.well-known/oauth-authorization-server", "/.well-known/oauth-protected-resource/mcp",
                         "/oauth/authorize", "/oauth-consent", path):
            self.http("GET", endpoint, 403, token=self.owner)
        self.register(403)
        self.decide(path, status=403)
        self.hub.request("/api/admin/oauth/clients", self.owner, {}, 403)
        set_access(True)
        location = self.decide(path)["redirect_uri"]
        grant = dict(client_id=client["client_id"], grant_type="authorization_code",
                     code=url.parse_qs(url.urlsplit(location).query)["code"][0],
                     code_verifier=self.verifier, redirect_uri=self.redirects[-1])
        set_access(False)
        self.http("POST", "/oauth/token", 403, grant, form=True)
        set_access(True)
        tokens = self.http("POST", "/oauth/token", data=grant, form=True)
        refresh = dict(grant_type="refresh_token", client_id=client["client_id"], refresh_token=tokens["refresh_token"])
        rpc = {"jsonrpc": "2.0", "id": 1, "method": "initialize"}
        for enabled in (True, False, True):
            set_access(enabled)
            self.http("POST", "/mcp", 200 if enabled else 403, rpc, tokens["access_token"])
            if not enabled:
                self.http("POST", "/oauth/token", 403, refresh, form=True)
                self.hub.request("/api/admin/oauth/clients", self.owner, None)
        rotated = self.http("POST", "/oauth/token", data=refresh, form=True)
        self.hub.request("/api/admin/plugins/mcp_http/disable", self.owner, {})
        set_access(False)
        self.hub.request_method("DELETE", "/api/admin/oauth/clients/" + client["client_id"], self.owner)
        set_access(True)
        self.http("POST", "/mcp", 404, rpc, rotated["access_token"])
        self.hub.request("/api/admin/plugins/mcp_http/enable", self.owner, {})
        self.http("POST", "/mcp", 401, rpc, rotated["access_token"])

    def test_discovery_restrictions_and_rate_limit(self):
        path = "/.well-known/oauth-authorization-server"
        self.assertNotIn("registration_endpoint", self.hub.request(path, None, None))
        self.hub.request("/oauth/register", None, {"redirect_uris": self.redirects}, 404)
        meta = self.http("GET", path)
        self.assertEqual(meta["registration_endpoint"], self.base + "/oauth/register")
        self.assertEqual(meta["token_endpoint_auth_methods_supported"], ["none", "client_secret_basic"])
        self.register(400, redirect_uris=self.redirects + ["http://public.example/cb"])
        self.register(400, redirect_uris=self.redirects * 5)
        self.register(400, scope="owner")
        self.register(400, token_endpoint_auth_method="client_secret_post")
        self.register(413, client_name="x" * 32768)
        self.http("POST", "/oauth/register", 403, {"redirect_uris": self.redirects},
                  Origin="https://other.example")
        for _ in range(16):
            self.register()
        self.register(429)
        self.assertEqual(self.hub.request("/api/admin/oauth/clients", self.owner, None)["clients"], [])
        agent = next(t for t in self.tokens() if t["name"] == "A")
        self.hub.request("/api/admin/oauth/clients", self.owner,
                         {"token_id": agent["id"], "redirect_uri": self.redirects[0]})

    def test_hosted_consent_and_denial(self):
        self.hub.stop(self.hub.server)
        web = Path(self.hub.cli[2]) / "web"
        web.mkdir()
        (web / "index.html").write_text("Web entry")
        self.hub.cli.extend(["--web-dir", str(web)])
        self.hub.start_on_current_port()
        before = self.tokens()
        path = self.begin(self.register())
        nav = {"Sec-Fetch-Site": "cross-site", "Sec-Fetch-Mode": "navigate",
               "Sec-Fetch-Dest": "document"}
        self.assertEqual(self.http("GET", "/oauth-consent", **nav), b"Web entry")
        self.http("GET", "/oauth-consent", 403, **{"Sec-Fetch-Site": "cross-site"})
        self.http("GET", path, 401)
        self.http("GET", path, 403, token=self.hub.a)
        self.http("GET", path, 404, token=self.owner, Host="other.example")
        self.decide(path, status=400)
        self.http("GET", path, token=self.owner)
        self.http("POST", path, 403, {"action": "approve"}, self.owner, Origin=self.base)
        for origin in ["", "https://other.example", "http://mcp.example:8443"]:
            self.http("POST", path, 403, {"action": "approve"}, self.owner,
                      Origin=origin, **{"X-MemoBaton-Admin": "1"})
        self.http("POST", path, 403, {"action": "approve"}, self.hub.a,
                  Origin=self.base, **{"X-MemoBaton-Admin": "1"})
        self.decide(path, status=422, token_id=1)
        result = self.decide(path, "deny")
        self.assertEqual(set(result), {"redirect_uri"})
        params = url.parse_qs(url.urlsplit(result["redirect_uri"]).query)
        self.assertEqual(params, {"error": ["access_denied"], "state": ["a&b"], "iss": [self.base]})
        self.decide(path, status=404)
        self.assertEqual(self.tokens(), before)

    def test_manual_consent_host_selection(self):
        agent = next(t for t in self.tokens() if t["name"] == "A")
        data = {"token_id": agent["id"], "redirect_uri": self.redirects[0], "issuer": self.base}
        for flag in ["true", "false"]:
            registered = self.hub.request("/api/admin/oauth/clients?web_consent=" + flag, self.owner, data)
            self.assertEqual("approval_secret" in registered, flag == "false")

    def test_transcript_consent_and_source_filters(self):
        # Exercise the actual OAuth -> MCP path with two synthetic sources.
        with sqlite3.connect(Path(self.hub.cli[2]) / "memobaton.sqlite3") as db:
            for source in ("desk", "phone"):
                sid = db.execute("INSERT INTO sources(name,kind) VALUES(?, 'file')", (source,)).lastrowid
                db.execute("INSERT INTO segments(source_id,started_at,ended_at,text) VALUES(?,?,?,?)",
                           (sid, "2026-01-01T00:00:00Z", "2026-01-01T00:00:01Z", "meeting " + source))

        def exchange(cid, path, **options):
            redirect = self.decide(path, **options)["redirect_uri"]
            code = url.parse_qs(url.urlsplit(redirect).query)["code"][0]
            return self.http("POST", "/oauth/token", data=dict(client_id=cid, code=code,
                             code_verifier=self.verifier, grant_type="authorization_code",
                             redirect_uri=self.redirects[-1]), form=True)["access_token"]

        def rpc(access, name=None, args=None, status=200):
            req = dict(jsonrpc="2.0", id=1, method="tools/list")
            if name:
                req.update(method="tools/call", params=dict(name=name, arguments=args or {}))
            return self.http("POST", "/mcp", status, req, access)

        def tools(access):
            return {t["name"] for t in rpc(access)["result"]["tools"]}

        def texts(access, name="get_transcripts", **args):
            rows = rpc(access, name, args)["result"]["structuredContent"]["items"]
            return {r["text"] for r in rows}

        client = self.register(token_endpoint_auth_method="none")
        cid = client["client_id"]
        path = self.begin(client)
        defaults = self.http("GET", path, token=self.owner)["scopes"]
        self.assertNotIn("transcript:read", defaults)
        first = exchange(cid, path)
        self.assertNotIn("get_transcripts", tools(first))
        denied = rpc(first, "get_transcripts")
        self.assertTrue("error" in denied or denied["result"].get("isError"))
        token = next(t for t in self.tokens() if t["client"] == "oauth")
        path = self.begin(client)
        self.http("GET", path, token=self.owner)
        self.decide(path, status=400, scopes=["transcript:write"])
        enabled = exchange(cid, path, scopes=defaults + ["transcript:read"])
        rpc(first, status=401)
        self.assertTrue({"get_transcripts", "search_transcript", "get_handoff"} <= tools(enabled))
        self.assertEqual(texts(enabled), {"meeting desk", "meeting phone"})
        self.http("GET", "/api/segments/1/audio", 401, token=enabled)

        # Keep the same identity and its source filter when editing category access.
        path = self.begin(client)
        self.http("GET", path, token=self.owner)
        self.hub.request_method("PATCH", "/api/admin/tokens/" + str(token["id"]),
                                self.owner, {"allowed_sources": ["desk"]})
        self.decide(path, status=400, scopes=defaults)
        rpc(enabled, status=401)
        self.decide(path, action="deny")
        path = self.begin(client)
        preview = self.http("GET", path, token=self.owner)
        self.assertEqual(preview["allowed_sources"], ["desk"])
        self.assertIn("transcript:read", preview["scopes"])
        restricted = exchange(cid, path, scopes=["transcript:read"])
        self.assertEqual(texts(restricted, "search_transcript", query="meeting"), {"meeting desk"})
        self.assertEqual(texts(restricted, source="phone"), set())
        self.assertNotIn("get_handoff", tools(restricted))
        path = self.begin(client)
        self.http("GET", path, token=self.owner)
        reduced = exchange(cid, path, scopes=defaults)
        rpc(restricted, status=401)
        self.assertNotIn("get_transcripts", tools(reduced))

        # A manual registration inherits the selected identity, including sources.
        self.hub.request("/api/admin/tokens", self.owner, dict(name="voice", scopes=["transcript:read"],
                                                              sources=["phone"]))
        tid = next(t["id"] for t in self.tokens() if t["name"] == "voice")
        endpoint = "/api/admin/oauth/clients"
        manual = self.hub.request(endpoint + "?web_consent=true", self.owner,
                                  dict(token_id=tid, issuer=self.base, redirect_uri=self.redirects[-1]))
        query = dict(client_id=manual["client_id"], redirect_uri=self.redirects[-1], state="manual",
                     resource=self.base + "/mcp", response_type="code", code_challenge_method="S256",
                     code_challenge=base64.urlsafe_b64encode(hashlib.sha256(self.verifier.encode()).digest()).decode().rstrip("="))
        path = "/api/admin/oauth/consent/" + self.http("GET", "/oauth/authorize?" + url.urlencode(query), 303).split("#")[1]
        self.assertEqual(self.http("GET", path, token=self.owner)["linked_grant"]["allowed_sources"], ["phone"])
        linked = exchange(manual["client_id"], path)
        self.assertEqual(texts(linked), {"meeting phone"})
        self.hub.request_method("DELETE", endpoint + "/" + manual["client_id"], self.owner)
        rpc(linked, status=401)

    def test_sensitive_manual_registration_rejected_before_writes(self):
        endpoint = "/api/admin/oauth/clients"
        # The management marker cannot be supplied directly, even by an owner.
        self.hub.request("/api/admin/tokens", self.owner,
                         {"name": "raw-device", "scopes": ["memory:read", "device:management"]}, 400)
        link = self.hub.request("/api/admin/pairing-links", self.owner,
                                dict(purpose="mobile_client", management=True, base_url=self.base))
        paired = self.hub.request("/api/pair/claim", None, dict(device_name="fixture", secret=link["secret"],
                                  expected_instance_id=link["instance_id"], expected_purpose="mobile_client"))
        permissions = self.hub.call("http", paired["token"], "get_my_permissions")
        self.assertEqual(["owner"], permissions["scopes"])
        device_id = next(t["id"] for t in self.tokens() if t["name"] == paired["token_name"])
        for web in ("true", "false"):
            self.hub.request(endpoint + "?web_consent=" + web, self.owner,
                             dict(token_id=device_id, issuer=self.base, redirect_uri=self.redirects[0]), 400)
        for i, scope in enumerate(["audio:upload", "transcript:write", "transcript:future",
                                   "recording:upload", "all_projects", "owner", "admin"]):
            for mixed in (False, True):
                name = f"sensitive-{i}-{mixed}"
                scopes = ["memory:read", scope] if mixed else [scope]
                if scope == "admin":
                    self.hub.request("/api/admin/tokens", self.owner, {"name": name, "scopes": scopes}, 400)
                    continue
                self.hub.request("/api/admin/tokens", self.owner, {"name": name, "scopes": scopes})
                tid = next(t["id"] for t in self.tokens() if t["name"] == name)
                data = dict(token_id=tid, issuer=self.base, redirect_uri=self.redirects[0])
                for web in ("true", "false"):
                    result = self.hub.request(endpoint + "?web_consent=" + web, self.owner, data, 400)
                    self.assertNotIn("approval_secret", str(result))
        self.assertFalse(self.hub.request(endpoint, self.owner, None)["clients"])
        with sqlite3.connect(Path(self.hub.cli[2]) / "memobaton.sqlite3") as db:
            self.assertEqual(db.execute("SELECT count(*) FROM app_kv WHERE key GLOB 'oauth.registration.v1.*'").fetchone()[0], 0)

    def test_sensitive_scope_change_and_legacy_registration(self):
        endpoint = "/api/admin/oauth/clients"
        agent = next(t for t in self.tokens() if t["name"] == "A")
        data = dict(token_id=agent["id"], issuer=self.base, redirect_uri=self.redirects[0])
        reg = self.hub.request(endpoint, self.owner, data)
        cid = reg["client_id"]
        data["client_id"] = cid
        query = dict(client_id=cid, redirect_uri=self.redirects[0], state="s", resource=self.base + "/mcp",
                     response_type="code", code_challenge_method="S256", code_challenge=base64.urlsafe_b64encode(
                         hashlib.sha256(self.verifier.encode()).digest()).decode().rstrip("="))
        auth = "/oauth/authorize?" + url.urlencode(query)
        result = self.http("POST", auth, 303, {"approval_secret": reg["approval_secret"]}, form=True, Origin=self.base)
        code = url.parse_qs(url.urlsplit(result).query)["code"][0]
        tokens = self.http("POST", "/oauth/token", data=dict(client_id=cid, code=code, code_verifier=self.verifier,
                           grant_type="authorization_code", redirect_uri=self.redirects[0]), form=True)
        rpc = {"jsonrpc":"2.0","id":1,"method":"initialize"}
        self.http("POST", "/mcp", 200, rpc, tokens["access_token"])
        path = "/api/admin/oauth/consent/" + self.http("GET", auth, 303).split("#")[1]
        self.http("GET", path, token=self.owner)
        pending = self.hub.request(endpoint, self.owner, {k: v for k, v in data.items() if k != "client_id"})
        scopes = agent["scopes"] + ["transcript:write"]
        self.hub.request_method("PATCH", "/api/admin/tokens/" + str(agent["id"]), self.owner, {"scopes": scopes})
        self.decide(path, status=400)
        pending_auth = "/oauth/authorize?" + url.urlencode(dict(query, client_id=pending["client_id"]))
        self.http("POST", pending_auth, 400, {"approval_secret": pending["approval_secret"]}, form=True, Origin=self.base)
        self.http("POST", "/mcp", 401, rpc, tokens["access_token"])
        self.http("POST", "/oauth/token", 400, dict(client_id=cid, grant_type="refresh_token",
                  refresh_token=tokens["refresh_token"]), form=True)
        self.http("POST", "/mcp", 200, rpc, self.hub.a)
        self.hub.stop(self.hub.server)
        # Simulate a registration accepted by an older hub. The saved and live
        # scopes match, so snapshot equality alone cannot reject this client.
        with sqlite3.connect(Path(self.hub.cli[2]) / "memobaton.sqlite3") as db:
            key = "oauth.registration.v1." + cid
            saved = json.loads(db.execute("SELECT value FROM app_kv WHERE key=?", (key,)).fetchone()[0])
            saved["linked"]["scopes"] = scopes
            db.execute("UPDATE app_kv SET value=? WHERE key=?", (json.dumps(saved), key))
        self.hub.start_on_current_port()
        self.http("GET", auth, 400)
        for web in ("true", "false"):
            self.hub.request(endpoint + "?web_consent=" + web, self.owner, data, 400)
        self.assertTrue(self.hub.request_method("DELETE", endpoint + "/" + cid, self.owner)["revoked"])
        self.http("POST", "/mcp", 200, rpc, self.hub.a)

    def test_manual_without_web_restart(self):
        endpoint = "/api/admin/oauth/clients"
        agent = next(t for t in self.tokens() if t["name"] == "A")
        data = dict(token_id=agent["id"], redirect_uri=self.redirects[0], issuer=self.base)
        first = self.hub.request(endpoint, self.owner, data)
        other = self.hub.request(endpoint, self.owner, data)
        cid = first["client_id"]
        data["client_id"] = cid
        challenge = base64.urlsafe_b64encode(hashlib.sha256(self.verifier.encode()).digest())
        query = dict(client_id=cid, redirect_uri=self.redirects[0], state="a", resource=self.base + "/mcp",
                     response_type="code", code_challenge_method="S256", code_challenge=challenge.decode().rstrip("="))
        auth = "/oauth/authorize?" + url.urlencode(query)

        def approve(reg, status):
            return self.http("POST", auth, status, {"approval_secret": reg["approval_secret"]},
                             form=True, Origin=self.base)

        def connect(reg):
            result = approve(reg, 303)
            approve(reg, 400)
            grant = dict(client_id=cid, code=url.parse_qs(url.urlsplit(result).query)["code"][0],
                         code_verifier=self.verifier, grant_type="authorization_code", redirect_uri=self.redirects[0])
            return self.http("POST", "/oauth/token", data=grant, form=True)

        old = connect(first)
        pending = self.hub.request(endpoint, self.owner, data)
        self.hub.stop(self.hub.server)
        with sqlite3.connect(Path(self.hub.cli[2]) / "memobaton.sqlite3") as db:
            raw = db.execute("SELECT value FROM app_kv WHERE key=?", ("oauth.registration.v1." + cid,)).fetchone()[0]
            for secret in (pending["approval_secret"], first["approval_secret"], old["access_token"], old["refresh_token"]):
                self.assertNotIn(secret, raw)
            self.assertNotIn("pin_hash", raw)
        self.hub.start_on_current_port()
        self.http("POST", "/mcp", 401, {}, old["access_token"])
        approve(pending, 400)
        self.hub.request(endpoint, self.hub.a, data, 403)
        for mismatch in (dict(redirect_uri=self.redirects[1]), dict(issuer="https://other.example"),
                         dict(token_id=next(t["id"] for t in self.tokens() if t["name"] == "B"))):
            self.hub.request(endpoint, self.owner, {**data, **mismatch}, 400)
        replaced = self.hub.request(endpoint, self.owner, data)
        fresh = self.hub.request(endpoint, self.owner, data)
        self.assertEqual(cid, fresh["client_id"])
        approve(pending, 400)
        approve(replaced, 400)
        current = connect(fresh)
        rpc = {"jsonrpc": "2.0", "id": 1, "method": "initialize"}
        self.hub.request_method("DELETE", endpoint + "/" + other["client_id"], self.owner)
        self.http("POST", "/mcp", 200, rpc, current["access_token"])
        self.http("GET", "/api/skill/tools", 401, token=current["access_token"])
        self.hub.request_method("DELETE", endpoint + "/" + cid, self.owner)
        self.hub.request(endpoint, self.owner, data, 400)
        self.http("POST", "/mcp", 401, rpc, current["access_token"])
        self.http("POST", "/mcp", 200, rpc, self.hub.a)

    def test_manual_presets_and_inflight_revoke(self):
        endpoint = "/api/admin/oauth/clients"
        self.hub.request("/api/projects", self.owner, {"id": "initial", "display_name": "initial"})
        grants = {}
        self.hub.request("/api/admin/tokens", self.owner, {"name": "admin", "agent_usage": "admin", "scopes": []}, 400)
        for usage in ["both", "read", "upload", "todos", "full"]:
            self.hub.request("/api/admin/tokens", self.owner, {"name": usage, "agent_usage": usage, "scopes": []})
            t = next(t for t in self.tokens() if t["name"] == usage)
            data = dict(token_id=t["id"], redirect_uri=self.redirects[0], issuer=self.base)
            reg = self.hub.request(endpoint + "?web_consent=true", self.owner, data, 200)
            grants[usage] = (t, reg["client_id"])
        self.hub.request("/api/projects", self.owner, {"id": "future", "display_name": "future"})
        self.hub.stop(self.hub.server)
        self.hub.start_on_current_port()
        for usage, (t, cid) in grants.items():
            query = dict(client_id=cid, redirect_uri=self.redirects[0], state="s", resource=self.base + "/mcp",
                         response_type="code", code_challenge_method="S256", code_challenge=base64.urlsafe_b64encode(
                             hashlib.sha256(self.verifier.encode()).digest()).decode().rstrip("="))
            auth = "/oauth/authorize?" + url.urlencode(query)
            path = "/api/admin/oauth/consent/" + self.http("GET", auth, 303).split("#")[1]
            scopes = self.http("GET", path, token=self.owner)["scopes"]
            self.assertEqual(scopes, t["scopes"])
            self.assertEqual("project:read" in scopes, usage in ("both", "read", "full"))
            self.assertNotIn("project:initial", scopes)
            self.assertNotIn("project:future", scopes)
            if usage == "read":
                self.hub.request_method("PATCH", "/api/admin/tokens/" + str(t["id"]), self.owner,
                                        {"allowed_sources": []})
                self.decide(path, status=400)
                self.http("GET", auth, 400)
                continue
            if usage == "todos":
                self.hub.call("http", self.owner, "revoke_connection", name=usage, token_id=t["id"], confirm=True)
                self.decide(path, status=404)
                self.http("GET", auth, 400)
                continue
            result = self.decide(path)["redirect_uri"]
            code = url.parse_qs(url.urlsplit(result).query)["code"][0]
            if usage == "both":
                self.hub.request_method("DELETE", endpoint + "/" + cid, self.owner)
            else:
                self.hub.request("/api/admin/tokens/revoke", self.owner, {"name": usage})
            self.http("POST", "/oauth/token", 400, dict(client_id=cid, code=code, code_verifier=self.verifier,
                      grant_type="authorization_code", redirect_uri=self.redirects[0]), form=True)

    def test_manual_web_consent(self):
        self.hub.stop(self.hub.server)
        web = Path(self.hub.cli[2]) / "web"
        web.mkdir()
        (web / "index.html").write_text("Web entry")
        self.hub.cli.extend(["--web-dir", str(web)])
        self.hub.start_on_current_port()
        before = self.tokens()
        agent = next(t for t in before if t["name"] == "A")
        remote = self.base
        local = self.hub.url.removesuffix("/mcp")
        for self.base, callback in [(remote, self.redirects[0]), (local, "http://127.0.0.1:8081/cb")]:
            registered = self.hub.request("/api/admin/oauth/clients", self.owner,
                {"issuer": self.base, "token_id": agent["id"], "redirect_uri": callback})
            self.assertNotIn("approval_secret", registered)
            cid = registered["client_id"]

            def begin(n):
                challenge = base64.urlsafe_b64encode(hashlib.sha256((n * 64).encode()).digest())
                query = dict(client_id=cid, redirect_uri=callback, response_type="code", state=n + "&s",
                             code_challenge_method="S256", code_challenge=challenge.decode().rstrip("="),
                             resource=self.base + "/mcp")
                path = "/oauth/authorize?"
                self.http("GET", path + url.urlencode(dict(query, redirect_uri=callback + "/bad")), 400)
                location = self.http("GET", path + url.urlencode(query), 303)
                prefix, handle = location.split("#")
                self.assertEqual(prefix, self.base + "/oauth-consent")
                endpoint = "/api/admin/oauth/consent/" + handle
                self.http("GET", endpoint, 404, token=self.owner, Host="other.example")
                self.http("GET", endpoint, 403, token=self.hub.a)
                self.decide(endpoint, status=400)
                preview = self.http("GET", endpoint, token=self.owner)
                self.assertEqual(preview["linked_grant"]["token_id"], agent["id"])
                self.assertEqual(preview["scopes"], agent["scopes"])
                self.assertEqual(preview["redirect_uri"], callback)
                self.assertEqual(preview["client_name"], "A")
                return endpoint

            def connect(n):
                path = begin(n)
                result = self.decide(path)["redirect_uri"]
                self.decide(path, status=404)
                self.assertEqual(result.split("?")[0], callback)
                params = url.parse_qs(url.urlsplit(result).query)
                self.assertEqual(params["state"], [n + "&s"])
                self.assertEqual(params["iss"], [self.base])
                grant = dict(client_id=cid, code=params["code"][0], code_verifier=n * 64,
                             grant_type="authorization_code", redirect_uri=callback)
                return self.http("POST", "/oauth/token", data=grant, form=True)["access_token"]

            rpc = {"jsonrpc": "2.0", "id": 1, "method": "initialize"}
            original = connect("1")
            stale = begin("0")
            self.hub.stop(self.hub.server)
            self.hub.start_on_current_port()
            self.decide(stale, status=404)
            self.http("POST", "/mcp", 401, rpc, original)
            original = connect("5")
            denial = self.decide(begin("2"), "deny")["redirect_uri"]
            self.assertEqual(url.parse_qs(url.urlsplit(denial).query),
                             {"state": ["2&s"], "iss": [self.base], "error": ["access_denied"]})
            self.http("POST", "/mcp", 200, rpc, original)
            current = connect("3")
            self.http("POST", "/mcp", 401, rpc, original)
            self.http("POST", "/mcp", 200, rpc, current)
            self.http("GET", "/api/skill/tools", 401, token=current)
            pending = begin("4")
            self.hub.request_method("DELETE", "/api/admin/oauth/clients/" + cid, self.owner)
            self.decide(pending, status=404)
            self.http("POST", "/mcp", 401, rpc, current)
            self.http("POST", "/mcp", 200, rpc, self.hub.a)
        self.assertEqual([t["id"] for t in self.tokens()], [t["id"] for t in before])

    def test_preset_no_refresh_and_identity_revoke(self):
        preset = self.hub.request("/api/admin/tokens", self.owner,
                                  {"name": "existing", "agent_usage": "both", "scopes": []})
        client = self.register(token_endpoint_auth_method="none", grant_types=["authorization_code"])
        path = self.begin(client)
        preview = self.http("GET", path, token=self.owner)
        self.assertEqual(set(preview["scopes"]), set(preset["scopes"]))
        callback = self.decide(path)["redirect_uri"]
        code = url.parse_qs(url.urlsplit(callback).query)["code"][0]
        grant = dict(client_id=client["client_id"], grant_type="authorization_code",
                     code=code, code_verifier=self.verifier, redirect_uri=self.redirects[-1])
        tokens = self.http("POST", "/oauth/token", data=grant, form=True)
        self.assertNotIn("refresh_token", tokens)
        identity = "oauth-" + client["client_id"].replace("-", "")
        self.hub.request("/api/admin/tokens/revoke", self.owner, {"name": identity})
        self.http("POST", "/mcp", 401, {}, tokens["access_token"])
        self.assertEqual(self.hub.call("http", preset["token"], "get_my_permissions")["principal"],
                         "existing")

    def test_reconnect(self):
        def start(client, n, status=303):
            verifier = str(n) * 64
            challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip("=")
            args = dict(client_id=client["client_id"], redirect_uri=self.redirects[-1],
                        response_type="code", resource=self.base + "/mcp", state=str(n),
                        code_challenge_method="S256", code_challenge=challenge)
            loc = self.http("GET", "/oauth/authorize?" + url.urlencode(args), status)
            if status == 303:
                path = "/api/admin/oauth/consent/" + loc.split("#")[1]
                self.http("GET", path, token=self.owner)
                return path

        def connect(client, n):
            path = start(client, n)
            loc = self.decide(path)["redirect_uri"]
            code = url.parse_qs(url.urlsplit(loc).query)["code"][0]
            grant = dict(grant_type="authorization_code", code=code, code_verifier=str(n)*64,
                         redirect_uri=self.redirects[-1])
            auth = base64.b64encode((client["client_id"] + ":" + client["client_secret"]).encode()).decode()
            return self.http("POST", "/oauth/token", data=grant, form=True,
                             Authorization="Basic " + auth)["access_token"]

        def clients():
            return {c["client_id"]: c for c in self.hub.request(
                "/api/admin/oauth/clients", self.owner, None)["clients"]}

        rpc = {"jsonrpc":"2.0","id":1,"method":"initialize"}
        first = self.register()
        cid = first["client_id"]
        original = connect(first, 1)
        tid = clients()[cid]["token_id"]
        abandoned = start(first, 0)
        current = start(first, 2)
        self.decide(abandoned, status=404)
        self.decide(current, "deny")
        self.http("POST", "/mcp", 200, rpc, original)
        replacement = connect(first, 3)
        self.http("POST", "/mcp", 401, rpc, original)
        self.assertEqual(tid, clients()[cid]["token_id"])
        pending_only = self.register()
        self.hub.stop(self.hub.server)
        db = sqlite3.connect(Path(self.hub.cli[2]) / "memobaton.sqlite3")
        try:
            entries = db.execute("SELECT value FROM app_kv WHERE key GLOB 'oauth.registration.v1.*'").fetchall()
            self.assertEqual(len(entries), 1)
            self.assertNotIn(first["client_secret"], entries[0][0])
            self.assertNotIn(replacement, entries[0][0])
            self.assertNotIn("request", json.loads(entries[0][0]))
        finally:
            db.close()
        self.hub.start_on_current_port()
        start(pending_only, 9, 400)
        self.http("POST", "/mcp", 401, rpc, replacement)
        self.assertFalse(clients()[cid]["authorized"])
        labels = self.hub.request("/api/admin/tokens", self.owner, None)["oauth_labels"]
        self.assertEqual(labels, {str(tid): {"client_name": "A", "callback_host": "cb7.example"}})
        live = connect(first, 4)
        self.assertEqual(tid, clients()[cid]["token_id"])
        self.assertEqual(len([t for t in self.tokens() if t["client"] == "oauth"]), 1)
        self.hub.request("/api/admin/oauth/clients", self.owner,
                         {"token_id":tid,"redirect_uri":self.redirects[-1]}, 400)
        self.hub.request(f"/api/admin/tokens/{tid}/rotate", self.owner, {}, 404)
        manual_id = next(t["id"] for t in self.tokens() if t["name"] == "A")
        manual = self.hub.request("/api/admin/oauth/clients", self.owner,
                                  {"token_id":manual_id,"redirect_uri":self.redirects[-1]})
        self.hub.request_method("DELETE", "/api/admin/oauth/clients/" + manual["client_id"], self.owner)
        self.assertEqual(self.hub.call("http", self.hub.a, "get_my_permissions")["principal"], "A")
        second = self.register()
        self.decide(start(second, 5), "deny")
        other = connect(second, 6)
        tid2 = clients()[second["client_id"]]["token_id"]
        self.assertNotEqual(tid, tid2)
        pending = start(first, 7)
        self.hub.request_method("DELETE", "/api/admin/oauth/clients/" + cid, self.owner)
        self.decide(pending, status=404)
        start(first, 8, 400)
        self.http("POST", "/mcp", 401, rpc, live)
        self.http("POST", "/mcp", 200, rpc, other)
        records = {t["id"]:t for t in self.tokens()}
        self.assertTrue(records[tid]["revoked_at"])
        self.assertFalse(records[tid2]["revoked_at"])
        waiting = start(second, 10)
        self.hub.request("/api/admin/tokens/revoke", self.owner, {"name":records[tid2]["name"]})
        self.decide(waiting, status=404)
        with sqlite3.connect(Path(self.hub.cli[2]) / "memobaton.sqlite3") as db:
            self.assertFalse(db.execute("SELECT key FROM app_kv WHERE key GLOB 'oauth.registration.v1.*'").fetchall())
        start(second, 9, 400)
        self.http("POST", "/mcp", 401, rpc, other)
        self.assertFalse(clients())

    def test_public_and_basic(self):
        for basic in (False, True):
            with self.subTest(basic=basic):
                client = self.register(**({} if basic else {"token_endpoint_auth_method": "none"}))
                cid = client["client_id"]
                self.assertEqual("client_secret" in client, basic)
                path = self.begin(client)
                preview = self.http("GET", path, token=self.owner)
                self.assertEqual(preview["redirect_uri"], self.redirects[-1])
                self.assertNotIn("client_secret", preview)
                self.assertCountEqual(preview["scopes"], ["project:read", "project:write", "commitments:read", "commitments:write"])
                self.assertNotIn("admin", preview["scopes"])
                result = self.decide(path)
                self.assertEqual(set(result), {"redirect_uri"})
                self.decide(path, status=404)
                location = result["redirect_uri"]
                self.assertEqual(location.split("?")[0], self.redirects[-1])
                params = url.parse_qs(url.urlsplit(location).query)
                self.assertEqual(params["state"], ["a&b"])
                self.assertEqual(params["iss"], [self.base])
                grant = dict(grant_type="authorization_code", code=params["code"][0],
                             code_verifier=self.verifier, redirect_uri=self.redirects[-1])
                headers = {}
                if basic:
                    self.http("POST", "/oauth/token", 400, dict(grant, client_id=cid), form=True)
                    secret = client["client_secret"]
                    headers["Authorization"] = "Basic " + base64.b64encode(f"{cid}:{secret}".encode()).decode()
                    self.http("POST", "/oauth/token", 401, grant, form=True, Authorization="Basic YTpi")
                else:
                    grant["client_id"] = cid
                self.http("POST", "/oauth/token", 400, dict(grant, code_verifier="b" * 64),
                          form=True, **headers)
                self.http("POST", "/oauth/token", 400, dict(grant, redirect_uri=self.redirects[0]),
                          form=True, **headers)
                tokens = self.http("POST", "/oauth/token", data=grant, form=True, **headers)
                access = tokens["access_token"]
                rpc = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                       "params": {"name": "get_my_permissions", "arguments": {}}}
                perms = self.http("POST", "/mcp", data=rpc, token=access)["result"]["structuredContent"]
                self.assertEqual(perms["principal"], "oauth-" + cid.replace("-", ""))
                self.assertEqual(set(perms["scopes"]), set(preview["scopes"]))
                self.http("GET", "/api/skill/tools", 401, token=access)
                self.http("GET", "/api/admin/tokens", 401, token=access)
                self.http("POST", "/mcp", 401, rpc, access, Host="other.example")
                refresh = dict(grant_type="refresh_token", client_id=cid, refresh_token=tokens["refresh_token"])
                self.http("POST", "/oauth/token", 400, dict(refresh, scope="owner"),
                          form=True, **headers)
                rotated = self.http("POST", "/oauth/token", data=dict(refresh, scope="mcp"),
                                    form=True, **headers)
                self.http("POST", "/mcp", 401, rpc, access)
                if basic:
                    self.hub.request_method("DELETE", "/api/admin/oauth/clients/" + cid, self.owner)
                else:
                    self.http("POST", "/oauth/token", 400, grant, form=True)
                self.http("POST", "/mcp", 401, rpc, rotated["access_token"])
                refresh["refresh_token"] = rotated["refresh_token"]
                self.http("POST", "/oauth/token", 401 if basic else 400, refresh, form=True, **headers)
                self.http("POST", "/mcp", data=rpc, token=self.hub.a)


if __name__ == "__main__":
    unittest.main()
