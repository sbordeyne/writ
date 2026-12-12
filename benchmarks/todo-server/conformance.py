#!/usr/bin/env python3
"""Checks a running todo-server against SPEC.md.

Usage: python3 conformance.py http://127.0.0.1:8080
Standard library only. Exits 0 when every check passes. Run it on a fresh database.
"""

import json
import re
import sys
import time
import urllib.error
import urllib.request

BASE = sys.argv[1].rstrip("/") if len(sys.argv) > 1 else "http://127.0.0.1:8080"
STAMP = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$")
failures = []


def call(method, path, body=None, raw=None):
    data = raw if raw is not None else (json.dumps(body).encode() if body is not None else None)
    req = urllib.request.Request(BASE + path, data=data, method=method)
    if data is not None:
        req.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(req, timeout=10) as r:
            status, text = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode()
    try:
        parsed = json.loads(text) if text else None
    except json.JSONDecodeError:
        parsed = text
    return status, parsed


def check(name, condition, detail=""):
    if not condition:
        failures.append(f"{name}: {detail}")
    print(("ok   " if condition else "FAIL ") + name + ("" if condition else f"  -- {detail}"))


def expect(name, got, status, keys=None):
    code, body = got
    check(name, code == status, f"status {code}, body {body!r}")
    if keys is not None and isinstance(body, dict):
        check(name + " (fields)", set(body) == set(keys), f"fields {sorted(body)}")
        for k in ("created_at", "updated_at"):
            if k in body:
                check(name + f" ({k} format)", bool(STAMP.match(str(body[k]))), body[k])
    if status >= 400 and code == status:
        check(name + " (error body)", isinstance(body, dict) and isinstance(body.get("error"), str), repr(body))
    return body


USER = ["id", "username", "created_at", "updated_at"]
TODO = ["id", "owner_id", "title", "body", "created_at", "updated_at"]
COMMENT = ["id", "owner_id", "todo_id", "body", "created_at", "updated_at"]

suffix = str(int(time.time() * 1000))
expect("health", call("GET", "/health"), 200)

ada = expect("create user", call("POST", "/users", {"username": "ada" + suffix}), 201, USER)
bob = expect("create second user", call("POST", "/users", {"username": "bob" + suffix}), 201, USER)
check("user id is an integer", isinstance(ada.get("id"), int), repr(ada))
check("created_at equals updated_at on create", ada.get("created_at") == ada.get("updated_at"), repr(ada))
expect("duplicate username", call("POST", "/users", {"username": "ada" + suffix}), 409)
expect("missing username", call("POST", "/users", {}), 400)
expect("empty username", call("POST", "/users", {"username": ""}), 400)
expect("wrong type", call("POST", "/users", {"username": 5}), 400)
expect("malformed json", call("POST", "/users", raw=b"{nope"), 400)
expect("get user", call("GET", f"/users/{ada['id']}"), 200, USER)
expect("missing user", call("GET", "/users/999999999"), 404)
expect("bad id", call("GET", "/users/abc"), 400)
users = expect("list users", call("GET", "/users"), 200)
check("list is ascending", isinstance(users, list) and [u["id"] for u in users] == sorted(u["id"] for u in users), repr(users)[:200])
time.sleep(0.01)
renamed = expect("update user", call("PUT", f"/users/{ada['id']}", {"username": "ada2" + suffix}), 200, USER)
check("update keeps created_at", renamed.get("created_at") == ada.get("created_at"), repr(renamed))
check("update moves updated_at", renamed.get("updated_at", "") > ada.get("updated_at", ""), repr(renamed))
expect("update to a taken name", call("PUT", f"/users/{ada['id']}", {"username": "bob" + suffix}), 409)

todo = expect("create todo", call("POST", "/todos", {"owner_id": ada["id"], "title": "t", "body": "b"}), 201, TODO)
expect("todo with missing owner", call("POST", "/todos", {"owner_id": 999999999, "title": "t", "body": "b"}), 422)
expect("todo without title", call("POST", "/todos", {"owner_id": ada["id"], "body": "b"}), 400)
expect("get todo", call("GET", f"/todos/{todo['id']}"), 200, TODO)
updated = expect("update todo", call("PUT", f"/todos/{todo['id']}", {"title": "t2", "body": "b2"}), 200, TODO)
check("update changes fields", updated.get("title") == "t2" and updated.get("body") == "b2", repr(updated))
expect("create bob's todo", call("POST", "/todos", {"owner_id": bob["id"], "title": "x", "body": "y"}), 201, TODO)
mine = expect("filter todos by owner", call("GET", f"/todos?owner_id={ada['id']}"), 200)
check("filter keeps only the owner's", isinstance(mine, list) and mine and all(t["owner_id"] == ada["id"] for t in mine), repr(mine)[:200])

comment = expect("create comment", call("POST", "/comments", {"owner_id": bob["id"], "todo_id": todo["id"], "body": "c"}), 201, COMMENT)
expect("comment on a missing todo", call("POST", "/comments", {"owner_id": bob["id"], "todo_id": 999999999, "body": "c"}), 422)
expect("comment by a missing user", call("POST", "/comments", {"owner_id": 999999999, "todo_id": todo["id"], "body": "c"}), 422)
expect("get comment", call("GET", f"/comments/{comment['id']}"), 200, COMMENT)
expect("update comment", call("PUT", f"/comments/{comment['id']}", {"body": "c2"}), 200, COMMENT)
on_todo = expect("filter comments by todo", call("GET", f"/comments?todo_id={todo['id']}"), 200)
check("comment filter", isinstance(on_todo, list) and [c["id"] for c in on_todo] == [comment["id"]], repr(on_todo))

expect("wrong method", call("PATCH", f"/todos/{todo['id']}", {"title": "x"}), 405)
expect("unknown path", call("GET", "/nope"), 404)

expect("delete todo", call("DELETE", f"/todos/{todo['id']}"), 204)
expect("deleted todo is gone", call("GET", f"/todos/{todo['id']}"), 404)
expect("its comments are gone", call("GET", f"/comments/{comment['id']}"), 404)
expect("delete user", call("DELETE", f"/users/{bob['id']}"), 204)
gone = expect("bob's todos are gone", call("GET", f"/todos?owner_id={bob['id']}"), 200)
check("cascade on user delete", gone == [], repr(gone))
expect("delete missing", call("DELETE", "/comments/999999999"), 404)

print(f"\n{len(failures)} failure(s)")
sys.exit(1 if failures else 0)
