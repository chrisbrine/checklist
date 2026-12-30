"""Release API transports. Never follow an API redirect with credentials."""
import hashlib
import http.client
import json
import os
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from urllib.parse import quote, urlsplit

from manifest import PROVIDERS, integer
from signatures import canonical, matches, require


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def retry(operation):
    for attempt in range(3):
        try:
            return operation()
        except urllib.error.HTTPError as error:
            error.close()
            if error.code not in (408, 409, 422, 429, 500, 502, 503, 504) or attempt == 2:
                raise
        except (urllib.error.URLError, ConnectionError, TimeoutError, http.client.IncompleteRead):
            if attempt == 2:
                raise
        time.sleep(0.25 * 2**attempt)


def request(url, method, headers, data=None, download=False):
    opener = urllib.request.build_opener(NoRedirect)
    for _ in range(5):
        req = urllib.request.Request(url, method=method, headers=headers, data=data)
        try:
            return opener.open(req, timeout=120)
        except urllib.error.HTTPError as error:
            if not download or error.code not in (301, 302, 303, 307, 308):
                raise
            error.close()
            url = error.headers.get("Location", "")
            require(urlsplit(url).scheme == "https", "unsafe redirect")
            headers = {}
    raise ValueError("too many redirects")


def copy_response(response, limit, sink=None):
    digest, count = hashlib.sha256(), 0
    while block := response.read(1024 * 1024):
        count += len(block)
        require(count <= limit, "oversized download")
        digest.update(block)
        if sink is not None:
            sink.write(block)
    return count, digest.hexdigest()


def chunks(path, prefix, suffix):
    if prefix:
        yield prefix
    with path.open("rb") as data:
        while block := data.read(1024 * 1024):
            yield block
    if suffix:
        yield suffix


@dataclass(frozen=True)
class Forge:
    name: str
    api: str
    uploads: str
    downloads: str
    authorization: str = field(repr=False)

    def api_call(self, suffix, value=None, method="GET"):
        headers = {"Authorization": self.authorization, "Content-Type": "application/json"}
        payload = None if value is None else canonical(value)
        with request(self.api + suffix, method, headers, payload) as response:
            raw = response.read(4 * 1024 * 1024)
        return json.loads(raw) if raw else None

    def lookup(self, release_tag):
        try:
            result = self.api_call("/tags/" + quote(release_tag, safe=""))
        except urllib.error.HTTPError as error:
            if error.code != 404:
                raise
            error.close()
            return None
        require(result["tag_name"] == release_tag, "unexpected release tag")
        integer(result["id"])
        return result

    def asset_path(self, release, asset):
        integer(asset["id"])
        prefix = "" if self.name == "github" else "/" + str(release["id"])
        return f'{prefix}/assets/{asset["id"]}'

    def download(self, release, asset, limit, sink=None):
        if self.name == "github":
            url = self.api + self.asset_path(release, asset)
        else:
            url = self.downloads + "/" + quote(release["tag_name"], safe="") + "/" + quote(asset["name"], safe="")
        headers = {"Authorization": self.authorization, "Accept": "application/octet-stream"}
        with request(url, "GET", headers, download=True) as response:
            return copy_response(response, limit, sink)

    def upload(self, release, path):
        matches(path.name, r"[a-zA-Z0-9.-]+")
        url = f'{self.uploads}/{release["id"]}/assets?name={path.name}'
        prefix, suffix = b"", b""
        mime = "application/octet-stream"
        if self.name == "gitea":
            boundary = os.urandom(24).hex()
            prefix = (f'--{boundary}\r\nContent-Disposition: form-data; name="attachment"; '
                      f'filename="{path.name}"\r\nContent-Type: {mime}\r\n\r\n').encode()
            suffix = f"\r\n--{boundary}--\r\n".encode()
            mime = "multipart/form-data; boundary=" + boundary
        length = len(prefix) + path.stat().st_size + len(suffix)
        headers = {"Authorization": self.authorization, "Content-Type": mime,
                   "Content-Length": str(length)}
        with request(url, "POST", headers, chunks(path, prefix, suffix)) as response:
            return json.loads(response.read(65536))


def primary():
    api = "https://git.nalgrove.home.arpa/api/v1/repos/chris/checklist/releases"
    return Forge("gitea", api, api, PROVIDERS[0]["base_url"], "token " + os.environ["GITEA_TOKEN"])


def providers():
    token = os.getenv("GITHUB_RELEASE_TOKEN") or os.environ["GITHUB_TOKEN"]
    api = "https://api.github.com/repos/chrisbrine/checklist/releases"
    uploads = api.replace("api.github.com", "uploads.github.com")
    return primary(), Forge("github", api, uploads, PROVIDERS[1]["base_url"], "Bearer " + token)
