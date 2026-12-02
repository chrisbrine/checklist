"""Provision the local Garage node through its container-local admin API."""

import http.client
import json
import os
from pathlib import Path
import re
import signal
import sys
import time
from urllib.parse import urlencode


def valid_bucket_name(name):
    # Full matching also rejects trailing newlines and non-ASCII characters.
    return (
        re.fullmatch(r"[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]", name)
        and ".." not in name
        and not re.fullmatch(r"[0-9]+(?:\.[0-9]+){3}", name)
        and not any(label.startswith("xn--") for label in name.split("."))
        and not name.endswith("-s3alias")
    )


class InitError(Exception):
    pass


def admin(endpoint, *, query=None, body=None, missing_ok=False):
    path = f"/v2/{endpoint}"
    if query:
        path += "?" + urlencode(query)
    conn = http.client.HTTPConnection("127.0.0.1", 3903, timeout=3)
    try:
        conn.request(
            "GET" if body is None else "POST",
            path,
            body=None if body is None else json.dumps(body),
            headers={
                "Authorization": "Bearer " + os.environ["GARAGE_ADMIN_TOKEN"],
                "Content-Type": "application/json",
            },
        )
        response = conn.getresponse()
        if missing_ok and response.status == 404:
            return None
        if response.status != 200:
            # Error bodies can contain credential values.
            raise InitError(f"Garage {endpoint} returned HTTP {response.status}")
        return json.load(response)
    finally:
        conn.close()


def configure_layout():
    for attempt in range(15):
        try:
            cluster = admin("GetClusterStatus")
            break
        except (ConnectionError, TimeoutError, http.client.RemoteDisconnected):
            if attempt == 14:
                raise InitError("Garage admin API did not start") from None
            time.sleep(1)
    nodes = cluster["nodes"]
    if len(nodes) != 1 or not nodes[0]["isUp"]:
        raise InitError("Garage must have one reachable node")
    if cluster["layoutVersion"] == 0:
        admin("UpdateClusterLayout", body={
            "roles": [{"id": nodes[0]["id"], "zone": "local", "tags": [],
                       "capacity": 1024 ** 3}],
        })
        admin("ApplyClusterLayout", body={"version": 1})


def provision(bucket_name):
    key_id = os.environ["CHECKLIST_S3_ACCESS_KEY"]
    secret_key = os.environ["CHECKLIST_S3_SECRET_KEY"]
    configure_layout()

    key = admin("GetKeyInfo", query={"id": key_id, "showSecretKey": "true"}, missing_ok=True)
    bucket = admin("GetBucketInfo", query={"globalAlias": bucket_name}, missing_ok=True)
    if key is not None:
        if key["secretAccessKey"] != secret_key or key["expired"]:
            raise InitError("Garage key conflicts with CHECKLIST_S3_ACCESS_KEY or CHECKLIST_S3_SECRET_KEY")
        if key["permissions"]["createBucket"] or any(
            bucket is None or existing["id"] != bucket["id"]
            for existing in key["buckets"]
        ):
            raise InitError("Garage key has access outside CHECKLIST_S3_BUCKET")
    else:
        admin("ImportKey", body={
            "accessKeyId": key_id, "secretAccessKey": secret_key, "name": "checklist",
        })

    if bucket is None:
        bucket = admin("CreateBucket", body={"globalAlias": bucket_name})
    admin("AllowBucketKey", body={
        "bucketId": bucket["id"],
        "accessKeyId": key_id,
        "permissions": {"read": True, "write": True, "owner": True},
    })


def deadline_expired(_signal, _frame):
    raise InitError("Garage initialization exceeded 45 seconds")


def main():
    bucket = os.environ.get("CHECKLIST_S3_BUCKET", "")
    if not valid_bucket_name(bucket):
        raise InitError("invalid CHECKLIST_S3_BUCKET")
    signal.signal(signal.SIGALRM, deadline_expired)
    signal.alarm(45)
    provision(bucket)
    Path("/run/garage-init/complete").touch()
    print("Garage initialization complete")


if __name__ == "__main__":
    try:
        main()
    except InitError as error:
        sys.exit(str(error))
    except Exception:
        sys.exit("Garage initialization failed")
