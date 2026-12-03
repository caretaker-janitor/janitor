#!/usr/bin/python
# Copyright (C) 2022 Jelmer Vernooij <jelmer@jelmer.uk>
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

"""OpenID support."""

import asyncio
import logging
import os
import uuid
from typing import Optional

import aiohttp
from aiohttp import web
from yarl import URL

# Seconds a user has to log in at the provider before the state cookie is gone.
LOGIN_STATE_MAX_AGE = 10 * 60

# Seconds the site trusts a user's groups before it asks the provider again.
USERINFO_MAX_AGE = 5 * 60


async def _fetch_userinfo(config_dict, access_token):
    async with config_dict["http_client_session"].get(
        config_dict["openid_config"]["userinfo_endpoint"],
        headers={"Authorization": f"Bearer {access_token}"},
        raise_for_status=True,
    ) as resp:
        userinfo = await resp.json()
    # Some providers send no groups claim, or null; is_admin reads it on every page.
    userinfo["groups"] = userinfo.get("groups") or []
    return userinfo


async def _refresh_access_token(config_dict, refresh_token):
    """Return new tokens, or None if the provider no longer accepts the grant."""
    oauth2_provider = config_dict["config"].oauth2_provider
    params = {
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": oauth2_provider.client_id or os.environ["OAUTH2_CLIENT_ID"],
        "client_secret": oauth2_provider.client_secret
        or os.environ["OAUTH2_CLIENT_SECRET"],
    }
    async with config_dict["http_client_session"].post(
        config_dict["openid_config"]["token_endpoint"], data=params
    ) as resp:
        # An expired or revoked grant gives 400 or 401 (RFC 6749, section 5.2).
        if resp.status in (400, 401):
            return None
        resp.raise_for_status()
        return await resp.json()


async def _store_user(conn, userinfo, refresh_token):
    await conn.execute(
        "INSERT INTO site_user (sub, userinfo, refresh_token) VALUES ($1, $2, $3) "
        "ON CONFLICT (sub) DO UPDATE SET userinfo = EXCLUDED.userinfo, "
        "refresh_token = EXCLUDED.refresh_token, refreshed = NOW()",
        userinfo["sub"],
        userinfo,
        refresh_token,
    )


async def current_userinfo(request, pool, sub):
    """Return the userinfo of a logged in user, or None if they are logged out.

    Once the stored userinfo is older than USERINFO_MAX_AGE, it is fetched
    from the provider again, so that changes to the user's groups and a
    revoked grant reach the site.
    """
    if not request.config_dict["openid_config"]:
        logging.warning("No OpenID configuration, so user %s is logged out", sub)
        return None
    async with pool.acquire() as conn:
        # Only one request refreshes. The others use the stored userinfo meanwhile.
        row = await conn.fetchrow(
            "UPDATE site_user SET refreshed = NOW() WHERE sub = $1 "
            "AND refreshed < NOW() - make_interval(secs => $2) "
            "RETURNING refresh_token",
            sub,
            USERINFO_MAX_AGE,
        )
        if row is None:
            return await conn.fetchval(
                "SELECT userinfo FROM site_user WHERE sub = $1", sub
            )
    tokens = None
    if row["refresh_token"] is not None:
        tokens = await _refresh_access_token(request.config_dict, row["refresh_token"])
    if tokens is None:
        async with pool.acquire() as conn:
            await conn.execute("DELETE FROM site_user WHERE sub = $1", sub)
        return None
    userinfo = await _fetch_userinfo(request.config_dict, tokens["access_token"])
    async with pool.acquire() as conn:
        await _store_user(
            conn, userinfo, tokens.get("refresh_token", row["refresh_token"])
        )
    return userinfo


@web.middleware
async def openid_middleware(request, handler):
    session_id = request.cookies.get("session_id")
    userinfo = None
    if session_id is not None:
        async with request.app.database.acquire() as conn:
            sub = await conn.fetchval(
                "SELECT userinfo->>'sub' FROM site_session WHERE id = $1", session_id
            )
        if sub is not None:
            userinfo = await current_userinfo(request, request.app.database, sub)
    request["user"] = userinfo
    resp = await handler(request)
    return resp


async def _site_path(request, raw: str) -> Optional[str]:
    """Return raw as a path, if it is on this site and one of its routes serves it."""
    try:
        url = URL(raw)
        host = url.host
    except ValueError:
        return None
    if url.absolute:
        # The login links carry the full URL of the page.
        site = request.app["external_url"] or request.url
        # Not origin(): it keeps a written default port, so :443 would not match.
        if (url.scheme, host, url.port) != (site.scheme, site.host, site.port):
            return None
        url = url.relative()
    elif url.scheme:
        return None
    match = await request.app.router.resolve(request.clone(rel_url=url))
    if match.http_exception is not None:
        return None
    return str(url)


async def handle_oauth_callback(request):
    code = request.query.get("code")
    state_code = request.query.get("state")
    if not state_code or request.cookies.get("state") != state_code:
        return web.Response(status=400, text="state variable mismatch")
    if not request.app["openid_config"]:
        raise web.HTTPNotFound(text="login disabled")
    token_url = URL(request.app["openid_config"]["token_endpoint"])
    redirect_uri = (request.app["external_url"] or request.url).join(
        request.app.router["oauth2-callback"].url_for()
    )
    params = {
        "code": code,
        "client_id": request.app["config"].oauth2_provider.client_id
        or os.environ["OAUTH2_CLIENT_ID"],
        "client_secret": request.app["config"].oauth2_provider.client_secret
        or os.environ["OAUTH2_CLIENT_SECRET"],
        "grant_type": "authorization_code",
        "redirect_uri": str(redirect_uri),
    }
    async with request.app["http_client_session"].post(token_url, data=params) as resp:
        if resp.status != 200:
            return web.json_response(
                status=resp.status,
                data={
                    "error": "token-error",
                    "message": f"received response {resp.status}",
                },
            )
        resp = await resp.json()
        if resp["token_type"].lower() != "bearer":
            return web.Response(
                status=500,
                text="Expected bearer token, got {}".format(resp["token_type"]),
            )
        access_token = resp["access_token"]
        refresh_token = resp.get("refresh_token")

    back_url = await _site_path(request, request.cookies.get("back_url", "/")) or "/"

    userinfo = await _fetch_userinfo(request.app, access_token)
    session_id = str(uuid.uuid4())
    async with request.app.database.acquire() as conn:
        await _store_user(conn, userinfo, refresh_token)
        await conn.execute(
            """
INSERT INTO site_session (id, userinfo) VALUES ($1, $2)
""",
            session_id,
            userinfo,
        )

    callback_path = request.app.router["oauth2-callback"].url_for()
    resp = web.HTTPFound(back_url)

    resp.del_cookie("state", path=callback_path)
    resp.del_cookie("back_url")
    resp.set_cookie(
        "session_id", session_id, secure=True, httponly=True, samesite="Strict"
    )
    return resp


async def discover_openid_config(app, oauth2_provider_base_url):
    url = URL(oauth2_provider_base_url) / ".well-known" / "openid-configuration"
    try:
        async with app["http_client_session"].get(url) as resp:
            if resp.status != 200:
                # TODO(jelmer): Fail? Set flag?
                logging.warning(
                    "Unable to find openid configuration (%s): %s",
                    resp.status,
                    await resp.read(),
                )
                return
            app["openid_config"] = await resp.json()
    except (aiohttp.ClientError, asyncio.TimeoutError):
        # Unlike a non-200 response, a connection failure raises instead
        # of returning - uncaught, it would abort the whole site's startup.
        logging.warning(
            "Unable to reach openid configuration at %s", url, exc_info=True
        )


async def handle_logout(request):
    session_id = request.cookies.get("session_id")
    if session_id is not None:
        async with request.app.database.acquire() as conn:
            await conn.execute("DELETE FROM site_session WHERE id = $1", session_id)
    resp = web.HTTPFound("/")
    resp.del_cookie("session_id")
    return resp


async def handle_login(request):
    state = str(uuid.uuid4())
    callback_path = request.app.router["oauth2-callback"].url_for()
    if not request.app["openid_config"]:
        raise web.HTTPNotFound(text="login is disabled on this instance")
    location = URL(request.app["openid_config"]["authorization_endpoint"]).with_query(
        {
            "client_id": request.app["config"].oauth2_provider.client_id
            or os.environ["OAUTH2_CLIENT_ID"],
            "redirect_uri": str(
                (request.app["external_url"] or request.url).join(callback_path)
            ),
            "response_type": "code",
            "scope": "openid email profile",
            "state": state,
        }
    )
    response = web.HTTPFound(location)
    response.set_cookie(
        "state",
        state,
        max_age=LOGIN_STATE_MAX_AGE,
        path=callback_path,
        httponly=True,
        secure=True,
    )
    if "url" in request.query:
        target = await _site_path(request, request.query["url"])
        if target is None:
            raise web.HTTPBadRequest(text="invalid url")
        response.set_cookie("back_url", target)
    return response


def setup_openid(app, oauth2_provider_base_url: Optional[str]):
    app.middlewares.insert(0, openid_middleware)
    app.router.add_get("/login", handle_login, name="login")
    app.router.add_post("/logout", handle_logout, name="logout")
    app.router.add_get("/oauth/callback", handle_oauth_callback, name="oauth2-callback")
    app["openid_config"] = None
    if oauth2_provider_base_url:
        app.on_startup.append(
            lambda app: discover_openid_config(app, oauth2_provider_base_url)
        )
