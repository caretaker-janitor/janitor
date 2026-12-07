#!/usr/bin/python
# Copyright (C) 2026 Jelmer Vernooij <jelmer@jelmer.uk>
#
# This program is free software; you can redistribute it and/or modify
# it under the terms of the GNU General Public License as published by
# the Free Software Foundation; either version 3 of the License, or
# (at your option) any later version.
#
# This program is distributed in the hope that it will be useful,
# but WITHOUT ANY WARRANTY; without even the implied warranty of
# MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
# GNU General Public License for more details.
#
# You should have received a copy of the GNU General Public License
# along with this program.  If not, see <https://www.gnu.org/licenses/>.

import asyncio
import logging

from aiohttp import ClientSession, web
from breezy.controldir import ControlDir

from janitor.site import webhook


async def test_main_tries_each_codebase_with_a_branch(aiohttp_server, caplog, tmp_path):
    branch = ControlDir.create_branch_convenience(str(tmp_path / "foo"))
    requests = []

    async def handle_codebases(request):
        requests.append(request.path)
        return web.json_response(
            [
                {"name": "foo", "branch_url": branch.user_url},
                {"name": "no-url", "branch_url": None},
                {"name": "gone", "branch_url": (tmp_path / "gone").as_uri()},
            ]
        )

    runner = web.Application()
    runner.router.add_get("/codebases", handle_codebases)
    server = await aiohttp_server(runner)

    # main() starts its own event loop, so it can not run inside this one.
    with caplog.at_level(logging.WARNING):
        await asyncio.to_thread(
            webhook.main, ["--runner-url", str(server.make_url("/")), "http://callback"]
        )

    assert requests == ["/codebases"]
    assert caplog.messages == [f"Ignoring branch with unknown forge: {branch.user_url}"]


async def test_get_codebases_by_urls_queries_runner(aiohttp_server):
    captured = {}

    async def handle_codebases(request):
        captured["query"] = request.query_string
        captured["branch_urls"] = request.query.getall("branch_url")
        return web.json_response(
            [{"name": "cb", "branch_url": "https://example.invalid/cb"}]
        )

    app = web.Application()
    app.router.add_get("/codebases", handle_codebases)
    server = await aiohttp_server(app)

    async with ClientSession() as session:
        rows = await webhook.get_codebases_by_urls(
            session,
            str(server.make_url("/")),
            ["https://example.invalid/cb/", "https://example.invalid/other"],
        )
    assert rows == [{"name": "cb", "branch_url": "https://example.invalid/cb"}]
    # Each candidate is passed both with and without a trailing slash.
    assert captured["branch_urls"] == [
        "https://example.invalid/cb",
        "https://example.invalid/cb/",
        "https://example.invalid/other",
        "https://example.invalid/other/",
    ]


async def test_parse_webhook_matches_rows_to_their_ref(aiohttp_client):
    repo = "https://git.launchpad.net/~user/example/+git/example"
    codebases = [
        {"name": name, "branch_url": f"{repo},branch={name}", "vcs_last_revision": rev}
        for name, rev in [("a", "git-v1:" + "1" * 40), ("b", "git-v1:" + "1" * 40)]
    ]

    async def handle_codebases(request):
        branch_urls = request.query.getall("branch_url")
        return web.json_response(
            [row for row in codebases if row["branch_url"] in branch_urls]
        )

    runner = web.Application()
    runner.router.add_get("/codebases", handle_codebases)
    runner_client = await aiohttp_client(runner)

    async def handle_webhook(request):
        async with ClientSession() as session:
            rows = [
                list(row)
                async for row in webhook.parse_webhook(
                    request, session, str(runner_client.make_url("/"))
                )
            ]
        return web.json_response(rows)

    app = web.Application()
    app.router.add_post("/webhook", handle_webhook)
    client = await aiohttp_client(app)
    resp = await client.post(
        "/webhook",
        headers={"X-Launchpad-Event-Type": "git:push:0.1"},
        json={
            "git_repository": "/~user/example/+git/example",
            "git_repository_path": "~user/example/+git/example",
            "ref_changes": {
                "refs/heads/a": {"new": {"commit_sha1": "1" * 40}},
                "refs/heads/b": {"new": {"commit_sha1": "2" * 40}},
            },
        },
    )
    # Both refs are looked up in one request, and each row is known only if
    # it is at the commit of its own ref.
    assert await resp.json() == [
        ["a", repo + ",branch=a", True],
        ["b", repo + ",branch=b", False],
    ]


def _launchpad_git_push(repository, path, ref_changes):
    # Shape of GitRefScanJob.composeWebhookPayload in Launchpad.
    body = {
        "git_repository": repository,
        "git_repository_path": path,
        "ref_changes": ref_changes,
    }
    assert webhook.LaunchpadGitPushSchema().validate(body) == {}
    return [
        (change.urls, change.after)
        for change in webhook.get_git_changes_from_launchpad_webhook(body)
    ]


def test_launchpad_git_push_updates_creates_and_deletes_refs():
    changes = _launchpad_git_push(
        "/~user/project/+git/repo",
        "~user/project/+git/repo",
        {
            "refs/heads/master": {
                "old": {"commit_sha1": "a" * 40},
                "new": {"commit_sha1": "b" * 40},
            },
            "refs/tags/1.0": {"old": {"commit_sha1": "c" * 40}, "new": None},
            "refs/tags/2.0": {"old": None, "new": {"commit_sha1": "d" * 40}},
        },
    )
    assert changes == [
        (
            [
                "https://git.launchpad.net/~user/project/+git/repo,branch=master",
                "git+ssh://git.launchpad.net/~user/project/+git/repo,branch=master",
            ],
            b"b" * 40,
        ),
        (
            [
                "https://git.launchpad.net/~user/project/+git/repo,ref=refs%2Ftags%2F2.0",
                "git+ssh://git.launchpad.net/~user/project/+git/repo,ref=refs%2Ftags%2F2.0",
            ],
            b"d" * 40,
        ),
        (["https://git.launchpad.net/~user/project/+git/repo"], None),
        (["git+ssh://git.launchpad.net/~user/project/+git/repo"], None),
    ]


def test_launchpad_git_push_to_default_repository():
    changes = _launchpad_git_push(
        "/~user/project/+git/project",
        "project",
        {"refs/heads/main": {"old": None, "new": {"commit_sha1": "e" * 40}}},
    )
    assert changes == [
        (
            [
                "https://git.launchpad.net/~user/project/+git/project,branch=main",
                "git+ssh://git.launchpad.net/~user/project/+git/project,branch=main",
                "https://git.launchpad.net/project,branch=main",
                "git+ssh://git.launchpad.net/project,branch=main",
            ],
            b"e" * 40,
        ),
        (["https://git.launchpad.net/~user/project/+git/project"], None),
        (["git+ssh://git.launchpad.net/~user/project/+git/project"], None),
        (["https://git.launchpad.net/project"], None),
        (["git+ssh://git.launchpad.net/project"], None),
    ]
