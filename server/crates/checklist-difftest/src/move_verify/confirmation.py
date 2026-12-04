"""Send only the verified proof to the independent owner signing service."""

import ssl
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, HTTPSHandler, ProxyHandler, Request, build_opener

from evidence import canonical, decode, require


class DirectConfirmation(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def confirm_owner(profile, proof):
    endpoint = urlsplit(profile["owner_confirmation_url"])
    require(endpoint.scheme == "https" and endpoint.hostname and not endpoint.username
            and not endpoint.password and not endpoint.fragment and not endpoint.query,
            "an independent HTTPS owner confirmation endpoint is required")
    context = ssl.create_default_context(cafile=profile.get("owner_confirmation_ca"))
    opener = build_opener(ProxyHandler({}), DirectConfirmation(), HTTPSHandler(context=context))
    request = Request(endpoint.geturl(), canonical(proof) + b"\n",
                      {"Content-Type": "application/json"}, method="POST")
    limit = 16384
    with opener.open(request) as response:
        require(response.status == 200, "owner confirmation did not return a decision")
        output = response.read(limit + 1)
    require(len(output) <= limit, "owner confirmation is too large")
    decision = decode(output)
    require(isinstance(decision, dict), "owner confirmation must be a JSON object")
    return decision
