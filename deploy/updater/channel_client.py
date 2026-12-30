"""Fetch a complete signed selection from one provider at a time."""
import hashlib
import http.client
import io
import os
import sys
import urllib.error
from pathlib import Path
from urllib.parse import urlsplit

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts/release"))
import forge
import manifest
from signatures import decode, require


class Unchanged(ValueError):
    """Authenticated exact replay of the active release. Never stage it."""


class Feed:
    """The test seam accepts only literal loopback addresses and never uses auth."""

    def __init__(self, provider, loopback=None):
        require(provider in manifest.PROVIDERS, "unknown provider")
        self.name = provider["id"]
        self.base = provider["base_url"]
        self.headers = {}
        self.github = None
        self.releases = {}
        if loopback is not None:
            url = urlsplit(loopback)
            require(url.scheme == "http" and url.hostname in ("127.0.0.1", "::1")
                    and url.port and not url.netloc.count("@") and not url.query
                    and not url.fragment, "invalid test feed")
            self.base = loopback
            return
        require(self.base.startswith("https://"), "HTTPS required")
        if self.name == "gitea" and os.getenv("GITEA_TOKEN"):
            self.headers["Authorization"] = "token " + os.environ["GITEA_TOKEN"]
        if self.name == "github" and os.getenv("GITHUB_RELEASE_TOKEN"):
            api = "https://api.github.com/repos/chrisbrine/checklist/releases"
            self.github = forge.Forge(self.name, api, "", self.base,
                                      "Bearer " + os.environ["GITHUB_RELEASE_TOKEN"])

    def download(self, tag, name, limit, sink):
        if self.github:
            if tag not in self.releases:
                self.releases[tag] = self.github.lookup(tag)
            release = self.releases[tag]
            require(release, "missing GitHub release")
            assets = [row for row in release["assets"] if row["name"] == name]
            require(len(assets) == 1, "missing or ambiguous release asset")
            return self.github.download(release, assets[0], limit, sink)
        with forge.request(f"{self.base}/{tag}/{name}", "GET", self.headers, download=True) as response:
            require(response.status == 200, "incomplete response")
            return forge.copy_response(response, limit, sink)

    def metadata(self, tag, name):
        data = io.BytesIO()
        self.download(tag, name, 65536, data)
        return data.getvalue()

    def fetch(self, stream, pins, floor, selection, folder):
        name = manifest.channel(stream)
        rolling = f"channel-{stream}"
        payload = self.metadata(rolling, name)
        detached = self.metadata(rolling, name + ".sig")
        if hashlib.sha256(payload).hexdigest() == floor.get("active_digest"):
            manifest.verify(payload, detached, pins, stream, 0)
            raise Unchanged(stream)
        doc = manifest.verify(payload, detached, pins, stream, floor["sequence"])
        require(version(doc["version"]) >= version(floor["version"]), "version downgrade")
        tag = manifest.tag(doc)
        require(self.metadata(tag, "SHA256SUMS") == manifest.sums(doc), "incorrect SHA256SUMS")
        for component, target in selection:
            row = doc["artifacts"][component][target]
            size = row["size_bytes"]
            require(size <= 2**30, "asset too large")
            with (folder / row["filename"]).open("xb") as output:
                actual = self.download(tag, row["filename"], size, output)
            require(actual == (size, row["sha256"]), "incorrect archive length or SHA-256")
        (folder / name).write_bytes(payload)
        (folder / (name + ".sig")).write_bytes(detached)
        return doc


def version(value):
    base, suffix = value.split("-")
    return tuple(int(n) for n in [*base.split("."), *suffix.split(".")[1:]])


def pull(stream, pins, floor, selection, work, feeds=None):
    manifest.channel(stream)
    failures = []
    trusted = decode(pins.read_bytes())
    for feed in feeds or map(Feed, manifest.PROVIDERS):
        folder = work / feed.name
        folder.mkdir()
        try:
            doc = feed.fetch(stream, trusted, floor, selection, folder)
            return doc, folder
        except Unchanged:
            raise
        except (OSError, http.client.HTTPException, ValueError, TypeError, KeyError,
                RecursionError, OverflowError) as error:
            if isinstance(error, urllib.error.HTTPError):
                error.close()
            # Do not log URLs, signed redirect parameters, or server responses.
            failures.append(f"{feed.name}: {type(error).__name__}")
    raise ValueError("no verified release (" + ", ".join(failures) + ")")
