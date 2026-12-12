#!/usr/bin/env python3
"""Upload the generated GPT animation packs to Forgejo's generic registry.

The packs are build artefacts and intentionally not committed to git.  Upload
them once (or after regenerating them) with:

    FORGE_TOKEN=... FORGEJO_LINK_REPO=shylock/pet \
        python3 scripts/upload_gpt_animations.py

Environment:
    FORGEJO_URL             server URL (default: https://forgejo.shylockhg.me)
    FORGE_TOKEN             access token with package write permission
    FORGEJO_USER            username for basic auth (default: shylock-bot)
    FORGEJO_PACKAGE_OWNER   package owner (default: shylock)
    FORGEJO_PACKAGE_NAME    package name (default: pet-gpt-animations)
    FORGEJO_PACKAGE_VERSION package version (default: gpt-2)
    FORGEJO_LINK_REPO       optional owner/repo to link the package to, e.g.
                            shylock/pet; the repository owner must match
                            FORGEJO_PACKAGE_OWNER. Without a link it only
                            appears on the owner's package page, not the
                            repository's page
"""

from __future__ import annotations

import base64
import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

DEFAULT_DIR = Path("pet-render/assets/gpt")
FJ_KEYS = Path.home() / ".local/share/forgejo-cli/keys.json"


def parse_link_repo(link_repo: str, owner: str) -> str:
    """Return the repository name to link, validating the owner prefix."""
    value = link_repo.strip()
    parts = value.split("/")
    if len(parts) == 1:
        repo_owner, repo_name = owner, parts[0]
    elif len(parts) == 2:
        repo_owner, repo_name = parts
    else:
        raise SystemExit(
            f"invalid FORGEJO_LINK_REPO {link_repo!r}: expected 'owner/repo' "
            "or 'repo'"
        )
    if not repo_owner or not repo_name:
        raise SystemExit(
            f"invalid FORGEJO_LINK_REPO {link_repo!r}: expected 'owner/repo' "
            "or 'repo'"
        )
    if repo_owner != owner:
        raise SystemExit(
            f"invalid FORGEJO_LINK_REPO {link_repo!r}: repository owner "
            f"{repo_owner!r} does not match package owner {owner!r}; the "
            "linked repository must belong to the package owner"
        )
    return repo_name


def find_token(server: str) -> str | None:
    token = os.environ.get("FORGE_TOKEN") or os.environ.get("GITEA_TOKEN")
    if token:
        return token
    try:
        host = urllib.parse.urlparse(server).hostname or server
        data = json.loads(FJ_KEYS.read_text("utf-8"))
        return data.get("hosts", {}).get(host, {}).get("token")
    except (OSError, ValueError, AttributeError):
        return None


def main() -> None:
    server = os.environ.get("FORGEJO_URL", "https://forgejo.shylockhg.me").rstrip("/")
    token = find_token(server)
    user = os.environ.get("FORGEJO_USER", "shylock-bot")
    owner = os.environ.get("FORGEJO_PACKAGE_OWNER", "shylock")
    package = os.environ.get("FORGEJO_PACKAGE_NAME", "pet-gpt-animations")
    version = os.environ.get("FORGEJO_PACKAGE_VERSION", "gpt-2")
    link_repo = os.environ.get("FORGEJO_LINK_REPO")
    link_repo_name = parse_link_repo(link_repo, owner) if link_repo else None
    if not token:
        raise SystemExit(
            "FORGE_TOKEN/GITEA_TOKEN is not set and no fj token was found in "
            f"{FJ_KEYS}"
        )

    files = sorted(
        path
        for path in DEFAULT_DIR.iterdir()
        if path.is_file() and path.suffix in {".petpack", ".gif", ".md", ".json"}
    )
    if not any(path.suffix == ".petpack" for path in files):
        raise SystemExit(
            f"no .petpack files in {DEFAULT_DIR}; "
            "run scripts/import_gpt_animations.py first"
        )

    auth = base64.b64encode(f"{user}:{token}".encode()).decode()
    for path in files:
        url = (
            f"{server}/api/packages/{urllib.parse.quote(owner)}/generic/"
            f"{urllib.parse.quote(package)}/{urllib.parse.quote(version)}/"
            f"{urllib.parse.quote(path.name)}"
        )
        request = urllib.request.Request(
            url,
            data=path.read_bytes(),
            method="PUT",
            headers={
                "Authorization": f"Basic {auth}",
                "Content-Type": "application/octet-stream",
            },
        )
        try:
            with urllib.request.urlopen(request, timeout=120) as response:
                print(f"{response.status} {path.name}")
        except urllib.error.HTTPError as error:
            body = error.read().decode("utf-8", "replace").strip()
            raise SystemExit(f"upload failed for {path.name}: HTTP {error.code} {body}") from error

    print(f"uploaded {len(files)} files to {owner}/{package}/{version}")

    if link_repo:
        url = (
            f"{server}/api/v1/packages/{urllib.parse.quote(owner)}/generic/"
            f"{urllib.parse.quote(package)}/-/link/"
            f"{urllib.parse.quote(link_repo_name or '')}"
        )
        request = urllib.request.Request(
            url,
            data=b"",
            method="POST",
            headers={"Authorization": f"Basic {auth}"},
        )
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                print(f"{response.status} linked to {link_repo}")
        except urllib.error.HTTPError as error:
            body = error.read().decode("utf-8", "replace").strip()
            raise SystemExit(
                f"package upload succeeded but linking to {link_repo} failed: "
                f"HTTP {error.code} {body}"
            ) from error


if __name__ == "__main__":
    main()
