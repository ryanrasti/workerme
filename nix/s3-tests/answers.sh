# What workerd needs of answers, against a store that misbehaves, and what seal must refuse by itself.
# usage: answers.sh <directory of this script>, in an empty directory
set -euo pipefail
source "$1/common.sh"
trap 'kill $(jobs -p) 2> /dev/null || true' EXIT
python3 "$1/store.py" 7120 2> store.log &
store=$!
start_seal 7120 7220
listening 7120
listening 7220

url=http://127.0.0.1:7220
fail() { echo "FAIL: $*" >&2; exit 1; }
region=us-east-1
s3() { # The answer's status and `Date`. Its body goes to $body_to, if set.
  curl --silent --max-time 30 --output "${body_to:-/dev/null}" --write-out '%{http_code} %header{date}' \
    --user client:client-secret --aws-sigv4 "aws:amz:$region:s3" "$@" || true
}
expect() { # <answer> <curl argument>...
  local got
  got=$(s3 "${@:2}")
  [[ $got == "$1" ]] || fail "${*:2}: got '$got' instead of '$1'"
}
logged() { # <text>: waits until the store logs it.
  for _ in {1..50}; do grep -q "$1" store.log && return; sleep 0.1; done
  fail "the store didn't log '$1'"
}
date="Sat, 01 Jan 2000 00:00:00 GMT"
head -c 8000000 /dev/zero > body

# workerd compares its clock to the store's by `Date`, on failures too.
expect "200 $date" --upload-file body "$url/bucket/200"
expect "204 $date" --request DELETE "$url/bucket/204"
expect "404 $date" "$url/bucket/404"
expect "304 $date" --header 'If-None-Match: "e"' "$url/bucket/304"
s3 --dump-header headers --header 'If-None-Match: "e"' "$url/bucket/304" > /dev/null
grep -qi '^etag: "e"' headers || fail "a 304 without the ETag"
expect "404 $date" --head "$url/bucket/404"
expect "503 $date" --upload-file body "$url/bucket/503"
expect "500 $date" --upload-file body "$url/bucket/500"
# Following it would go around seal.
expect "503 $date" --upload-file body "$url/bucket/307"

expect "503 $date" "$url/bucket/101"

# An early answer is passed on at once, and the rest of the upload isn't sent.
expect "412 $date" --max-time 20 --upload-file body --header 'If-None-Match: *' "$url/bucket/412"
logged "seal left an upload"

# The store's checksums are of the ciphertext.
s3 --dump-header headers --upload-file body "$url/bucket/200" > /dev/null
grep -qi '^etag: "e"' headers || fail "no ETag"
if grep -qi checksum headers; then fail "passed on the store's checksum"; fi

upload="uploadId=x.$(printf '07%.0s' {1..16})"
part='<Part><PartNumber>1</PartNumber><ETag>e</ETag></Part>'
complete="<CompleteMultipartUpload>$part</CompleteMultipartUpload>"
body_to=parts expect "200 $date" --dump-header headers "$url/bucket/200?$upload"
grep -qix $'content-type: application/xml\r' headers || fail "passed on the type of the store's XML"
if grep -qi '^content-encoding' headers; then fail "passed on the encoding of the store's XML"; fi
grep -q '<Size>1</Size>' parts || fail "no part"
body_to=completed expect "200 $date" --data "$complete" "$url/bucket/200?$upload"
grep -q '<ETag>' completed || fail "no ETag"
if grep -i checksum parts completed; then fail "passed on the store's checksum"; fi

# The client's are of the plaintext, which the store must not learn about.
checksum='<ChecksumCRC32>AAAAAA==</ChecksumCRC32></Part>'
expect "200 $date" --data "${complete/'</Part>'/$checksum}" "$url/bucket/200?$upload"

# The store can't choose the random part of an upload's ID.
body_to=planted expect "200 $date" --request POST "$url/bucket/planted?uploads"
if grep -qF planted. planted; then fail "passed on a planted upload ID"; fi
grep -Eq '<UploadId>x\.[0-9a-f]{32}</UploadId>' planted || fail "no upload ID"

# What describes the store's connection.
s3 --dump-header headers "$url/bucket/hop" > /dev/null
if grep -i hop headers; then fail "passed on hop-by-hop headers"; fi

# A list of parts that never ends.
expect "503 $date" --max-time 20 --data "$complete" "$url/bucket/endless?$upload"
[[ $(grep -c 'GET /bucket/endless' store.log) == 10 ]] || fail "listed more than 10,000 parts"
expect "503 $date" --max-time 20 --data "$complete" "$url/bucket/stuck?$upload"
[[ $(grep -c 'GET /bucket/stuck' store.log) == 2 ]] || fail "listed the same parts again"

# seal holds the ETags of all parts.
expect "503 $date" --data "$complete" "$url/bucket/huge?$upload"

# An empty object has no last byte.
: > empty
expect "200 $date" --upload-file empty "$url/bucket/kept"
expect "200 $date" "$url/bucket/kept"
expect "416 $date" --header 'Range: bytes=-1' "$url/bucket/kept"
expect "416 $date" --head --header 'Range: bytes=-1' "$url/bucket/kept"

# A client that leaves mid-download takes the store's connection with it.
expect "200 $date" --upload-file body "$url/bucket/stall"
s3 --max-time 1 "$url/bucket/stall" > /dev/null
logged "seal left a download"

# XML can carry a tab, so a name may have one.
expect "200 $date" --upload-file body "$url/bucket/a%09/200"

# A form is an object like any other.
expect "200 $date" --upload-file body --header 'Content-Type: multipart/form-data; boundary=b' \
  "$url/bucket/form"

# `x-id` changes nothing.
expect "200 $date" --upload-file body "$url/bucket/200?x-id=UploadPart"

# A write that may have happened is a 503, and is never sent twice.
expect "503 " --upload-file body "$url/bucket/drop"
expect "503 $date" --request POST "$url/bucket/cut?uploads"
expect "503 $date" --data "$complete" "$url/bucket/cut?$upload"
expect "503 $date" --request POST "$url/bucket/200?uploads" # Has an empty body.
expect "503 $date" --request POST "$url/bucket/failed?uploads"
expect "503 $date" --request DELETE "$url/bucket/503"
[[ $(grep -c 'DELETE /bucket/503' store.log) == 1 ]] || fail "sent a write again"

# Refused by seal, so without the store's `Date`.
puts=$(wc -l < store.log)
expect "501 " --upload-file body --header 'x-amz-copy-source: /bucket/a' "$url/bucket/200"
expect "501 " --upload-file body --header 'x-amz-unknown: 1' "$url/bucket/200"
expect "501 " --upload-file body --header 'Content-Encoding: aws-chunked' "$url/bucket/200"
expect "501 " --upload-file body --header 'Content-Encoding: AWS-Chunked' "$url/bucket/200"
expect "501 " --upload-file body "$url/bucket/200?acl"
expect "501 " "$url/bucket/200?versionId=1"
expect "501 " "$url/bucket/200?partNumber=1"
expect "501 " "$url/bucket?location"
expect "400 " --upload-file body "$url/bucket/%20"
expect "400 " "$url/bucket/%09%20"
expect "400 " --upload-file body "$url/bucket/a%01"
expect "400 " --request POST "$url/bucket/a%01?uploads"
expect "400 " --upload-file body "$url/bucket/a%EF%BF%BF"
expect "400 " --upload-file body "$url/bucket/a%EF%BF%BE"
# Conditions that S3 doesn't have for the operation, or that are empty.
since='Sat, 01 Jan 2000 00:00:00 GMT'
expect "501 " --upload-file body --header "If-Unmodified-Since: $since" "$url/bucket/200"
expect "501 " --upload-file body --header "If-Modified-Since: $since" "$url/bucket/200"
expect "501 " --request DELETE --header 'If-None-Match: "e"' "$url/bucket/200"
expect "501 " --request DELETE --header "If-Unmodified-Since: $since" "$url/bucket/200"
expect "501 " --request POST --header 'If-None-Match: *' "$url/bucket/200?uploads"
expect "501 " --upload-file body --header 'If-None-Match;' "$url/bucket/200"
expect "501 " --upload-file body --header 'If-Match;' "$url/bucket/200"
expect "501 " --request DELETE --header 'If-Match;' "$url/bucket/204"
expect "501 " --data "$complete" --header 'If-None-Match;' "$url/bucket/200?$upload"
expect "501 " --header 'If-Match;' "$url/bucket/200"
expect "501 " --head --header 'If-Match;' "$url/bucket/200"
expect "501 " "$url/"
# The body could be an object's contents, and would be stored as it is.
expect "501 " --request PUT --data-binary @body "$url/bucket/"
expect "501 " --request PUT --data-binary @body "$url/bucket"
expect "501 " --request DELETE "$url/bucket/"
# These would be about the object, not an upload.
expect "404 " --request DELETE "$url/bucket/204?uploadId=.${upload#*.}"
expect "404 " --upload-file body "$url/bucket/200?partNumber=1&uploadId=.${upload#*.}"
expect "400 " "$url/bucket?list-type=2$(printf '&a%s' {1..16})"
expect "501 " --form key=200 --form file=@body "$url/bucket"
# Before it reads the body.
python3 - << 'PYTHON'
import socket
form = socket.create_connection(("127.0.0.1", 7220), timeout=10)
form.sendall(
    b"POST /bucket HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n"
    b"Content-Type: Multipart/Form-Data; boundary=b\r\n\r\n"
)
start = (
    b'--b\r\nContent-Disposition: form-data; name="key"\r\n\r\n200\r\n'
    b'--b\r\nContent-Disposition: form-data; name="file"; filename="f"\r\n\r\n'
)
form.sendall(b"%x\r\n%s\r\n" % (len(start), start))
assert form.recv(100).startswith(b"HTTP/1.1 403 ")  # Though the form hasn't ended.
PYTHON
[[ $(s3 --user client:wrong "$url/bucket/200") == 403* ]] || fail "took a wrong secret"
[[ $(s3 --user other:client-secret "$url/bucket/200") == 403* ]] || fail "took a wrong ID"
[[ $(curl --silent --output /dev/null --write-out '%{http_code}' "$url/bucket/200") == 403 ]] ||
  fail "took an unsigned request"
# As seal's own requests are, which someone may have seen.
expect "403 " --header 'Host: 127.0.0.1:7120' "$url/bucket/200"
huge=${complete/<ETag>e/<ETag>$(printf 'e%.0s' {1..2000})}
expect "400 " --data "$huge" "$url/bucket/200?$upload"
# One spelling of each URL, and one value for each parameter and header.
expect "400 " "$url/bucket/a%2F200"
expect "400 " "$url/bucket/%32%30%30"
expect "400 " "$url/bucket/%FF"
expect "400 " "$url/bucket/a+200"
expect "400 " "$url/bucket?list-type=2&prefix=a/b"
expect "400 " "$url/bucket?list-type=2&prefix=a&prefix=b"
expect "400 " --upload-file body --header 'Content-Type: a' --header 'content-type: b' "$url/bucket/200"
# Signed too long ago, or for another service.
expect "403 " --header 'x-amz-date: 20000101T000000Z' "$url/bucket/200"
hash="x-amz-content-sha256: $(sha256sum < /dev/null | cut -d ' ' -f 1)"
expect "400 " --header "$hash" --aws-sigv4 "aws:amz:$region:sts" "$url/bucket/200"
expect "501 " --header 'x-amz-content-sha256: STREAMING-AWS4-HMAC-SHA256-PAYLOAD' "$url/bucket/200"
# Bodies that aren't the ones signed.
expect "400 " --request POST --data "$complete" --header "$hash" "$url/bucket/200?$upload"
[[ $(wc -l < store.log) == "$puts" ]] || fail "a refused request reached the store"

# A client that reads the answer only once it has sent its whole body still gets it.
python3 - <<'PYTHON'
import http.client
connection = http.client.HTTPConnection("127.0.0.1", 7220)
connection.request("PUT", "/bucket/200", bytes(32_000_000))
assert connection.getresponse().status == 403
PYTHON

# What an unsigned request can make seal hold.
for i in 1 2 3 4; do echo "X-Long-$i: $(head -c 80000 /dev/zero | tr '\0' a)"; done > long
expect "431 " --header @long "$url/bucket/200"

kill "$store"
wait "$store" 2> /dev/null || true
expect "503 " "$url/bucket/200"
echo "answers are right"
