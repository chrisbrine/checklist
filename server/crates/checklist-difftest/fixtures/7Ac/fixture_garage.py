"""Manage a private bucket on the disposable Garage qualification service."""

import os
from pathlib import Path
import sys
from urllib.parse import urlencode, urlsplit
from urllib.error import HTTPError
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

from evidence import canonical, decode, require
from garage import Garage


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def admin(operation, *, body=None, method=None, **query):
    endpoint = urlsplit(os.environ["CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN"])
    require(endpoint.scheme == "http" and endpoint.hostname == "127.0.0.1"
            and endpoint.port and not endpoint.username and not endpoint.password
            and not endpoint.path and not endpoint.query and not endpoint.fragment,
            "Garage administration must use the disposable loopback endpoint")
    token = Path(os.environ["CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN_TOKEN_FILE"]).read_text().strip()
    url = endpoint.geturl() + "/v2/" + operation + "?" + urlencode(query)
    req = Request(url, data=canonical(body) if body is not None else None, method=method,
                  headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"})
    with build_opener(ProxyHandler({}), NoRedirect).open(req, timeout=15) as response:
        data = response.read(65537)
    require(len(data) <= 65536, "Garage fixture response is too large")
    return decode(data) if data else None


def find_bucket(alias):
    try:
        return admin("GetBucketInfo", globalAlias=alias)
    except HTTPError as error:
        if error.code == 404:
            return None
        raise


def data_plane():
    for name, file_var, value_var in (
        ("AWS_ACCESS_KEY_ID", "CHECKLIST_3I_S3_ACCESS_FILE", "CHECKLIST_7AB_S3_ACCESS"),
        ("AWS_SECRET_ACCESS_KEY", "CHECKLIST_3I_S3_SECRET_FILE", "CHECKLIST_7AB_S3_SECRET"),
    ):
        # A mixed gate also exports root-only assembled fixture paths.
        if value_var in os.environ:
            os.environ[name] = os.environ[value_var]
        else:
            os.environ[name] = Path(os.environ[file_var]).read_text().strip()


def allow_bucket(bucket_id):
    data_plane()
    access = os.environ["AWS_ACCESS_KEY_ID"]
    admin("AllowBucketKey", body={"bucketId": bucket_id, "accessKeyId": access,
                                 "permissions": {"read": True, "write": True, "owner": True}})
    return access


def remove_bucket(bucket_id, destination):
    data_plane()
    garage = Garage(destination, 10)
    for page in garage.client.get_paginator("list_objects_v2").paginate(Bucket=garage.bucket):
        for item in page.get("Contents", ()):
            garage.client.delete_object(Bucket=garage.bucket, Key=item["Key"])
    for page in garage.client.get_paginator("list_multipart_uploads").paginate(Bucket=garage.bucket):
        for item in page.get("Uploads", ()):
            garage.client.abort_multipart_upload(Bucket=garage.bucket, Key=item["Key"], UploadId=item["UploadId"])
    admin("DeleteBucket", method="POST", id=bucket_id)


if __name__ == "__main__":
    if sys.argv[1] == "create":
        bucket = admin("CreateBucket", body={"globalAlias": sys.argv[2]})
        allow_bucket(bucket["id"])
        print(bucket["id"])
    else:
        bucket_id, endpoint, bucket = sys.argv[2:]
        remove_bucket(bucket_id, {"endpoint": endpoint, "bucket": bucket, "region": "us-east-1"})
