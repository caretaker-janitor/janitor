#!/usr/bin/python3
# Copyright (C) 2018 Jelmer Vernooij <jelmer@jelmer.uk>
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

from typing import Optional

import asyncpg
from aiohttp import ClientResponseError
from yarl import URL

from .schedule import do_schedule


class RunNotFound(Exception):
    """The run to review does not exist."""


async def store_review(
    conn,
    session,
    runner_url,
    run_id: str,
    verdict: str,
    comment: Optional[str],
    reviewer: str,
    is_qa_reviewer: bool,
):
    async with conn.transaction():
        if verdict == "reschedule":
            verdict = "rejected"

            run = await conn.fetchrow(
                "SELECT campaign, codebase FROM run WHERE id = $1", run_id
            )
            if run is None:
                raise RunNotFound(run_id)
            await do_schedule(
                conn,
                campaign=run["campaign"],
                refresh=True,
                requester=f"reviewer ({reviewer})",
                bucket="default",
                codebase=run["codebase"],
            )

        if verdict != "abstained" and is_qa_reviewer:
            try:
                async with session.post(
                    URL(runner_url) / "runs" / run_id,
                    json={"publish_status": verdict},
                    raise_for_status=True,
                ):
                    pass
            except ClientResponseError as e:
                # The runner answers 400 for a run id it cannot parse.
                if e.status not in (400, 404):
                    raise
                raise RunNotFound(run_id) from e
        try:
            await conn.execute(
                "INSERT INTO review (run_id, comment, reviewer, verdict) VALUES "
                " ($1, $2, $3, $4) ON CONFLICT (run_id, reviewer) "
                "DO UPDATE SET verdict = EXCLUDED.verdict, comment = EXCLUDED.comment, "
                "reviewed_at = NOW()",
                run_id,
                comment,
                reviewer,
                verdict,
            )
        except asyncpg.ForeignKeyViolationError as e:
            if e.constraint_name != "review_run_id_fkey":
                raise
            raise RunNotFound(run_id) from e
