# seal

An S3 proxy that encrypts object contents. It is stateless, listens on loopback, and rewrites HTTP:
it verifies the client's signature, transforms the body, and signs the request to the store. Clients use
the store's own credentials, so pointing one at seal changes only its endpoint.

Where to look in [`src`](src):

- **The core guarantee**: the bucket can't read objects' contents, and altering them is detected, within
  [limits](#what-it-protects). [`object/block.rs`](src/object/block.rs) encrypts and authenticates each block
  for one place in one object, and [`object.rs`](src/object.rs) says which block belongs where. They also
  specify the format.
- **Applying it**: [`proxy.rs`](src/proxy.rs) has the S3 operations. What goes to the store is an `Outgoing`
  ([`body.rs`](src/body.rs)): nothing, what those two sealed, or XML that seal wrote. A client's body can't
  become one.
- **Which requests are accepted**: [`request.rs`](src/request.rs) parses the URL, in one spelling only,
  [`signature.rs`](src/signature.rs) checks the signature, with the AWS SDK's `aws-sigv4`, and the body's hash,
  and [`access.rs`](src/access.rs) lists the operations, parameters and headers.
- **The rest**: [`store.rs`](src/store.rs) signs and sends the store's requests, with `hyper` and `rustls`,
  [`xml.rs`](src/xml.rs) has the XML documents that seal reads and writes, with `quick-xml`,
  [`error.rs`](src/error.rs) has seal's own errors, [`service.rs`](src/service.rs) ties them together, and [`main.rs`](src/main.rs) reads the settings.

## Running it

| Variable | |
|---|---|
| `SEAL_KEY_0`, `SEAL_KEY_1`, … | The seal keys, each 64 hex digits. New objects use the last |
| `SEAL_LISTEN` | `127.0.0.1:9000` by default |
| `AWS_ENDPOINT_URL` | The store, `http[s]://<host>[:<port>]`. Requests are path-style |
| `AWS_REGION` | The store's region; `auto` by default, as for R2 |
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | The store's credentials, which clients must sign with too |

On NixOS, use the module `nixosModules.seal` ([`nix/seal/module.nix`](../../nix/seal/module.nix)).

`nix flake check` tests it, including with [versitygw](https://github.com/versity/versitygw)'s S3 test
suite ([`nix/s3-tests`](../../nix/s3-tests)).

## Operations

| Request | Action |
|---|---|
| PUT, UploadPart | Encrypt. The plaintext length must be known up front |
| GET | Decrypt; rewrite lengths and ranges |
| HEAD, ListObjectsV2, ListParts | Rewrite sizes |
| CreateMultipartUpload, AbortMultipartUpload, DELETE | Pass through, but for upload IDs |
| Create, delete or HEAD a bucket | Pass through |
| CompleteMultipartUpload | Check the parts with ListParts, then pass through |
| Anything else, copies and `aws-chunked` bodies included | Refuse |

- workerd's cluster and R2 binding send only the requests in the table, never copies, `DeleteObjects`
  or `aws-chunked` bodies.
- **Requests that aren't exactly one of these:** refuse them, as what seal ignored could change what a request
  means: an unknown query parameter, a body where none belongs (a new bucket's too), or a URL like
  `/<bucket>/`, except to list.
- **Signatures:** only SigV4 in the `Authorization` header, at most 15 minutes old, for S3 in any region. No
  presigned URLs or form uploads. `host` and all `x-amz-*` headers must be signed. As in S3, others needn't be:
  workerd signs none, conditions and ranges included.
- **Body hashes:** if the client signed one, the store doesn't get the last block until it's checked. workerd
  signs `UNSIGNED-PAYLOAD`, which is accepted: then only the connection protects the body.
- **URLs:** refuse any spelling but SigV4's, `.` and `..` in paths, and repeated parameters, so nobody can read
  one differently. Refuse repeated headers too.
- **Range reads** need the object's first block too. A second request gets the others, with `If-Match`
  and the first's ETag, so both are of one version.
- **Upload IDs:** add random bytes to the store's ID when an upload is created, and strip them from
  later requests (`UploadId`). Responses carry the client's ID.
- **Bad block:** an error, never "not found" or stored bytes. Mid-body, break the connection.
- **Pass through unchanged:** ETags, errors' statuses and codes, and the store's `Date`. workerd's leader election and clock
  check depend on them. Never retry a request.
- **No answer from the store, a 1xx, one cut short, or an error after a 200:** a 503, as whether the request had any
  effect isn't known. So is an answer, such as a 412, lost because the store closed the connection before it had
  read the upload.
- **XML:** nothing is passed on as it came. seal reads the elements that it knows, and writes its own document
  of them, as another reader could find in the rest what seal didn't: an upload ID in a comment, for example.
  Of an error, that's `Code` and `Message`. Other errors, and answers without a document, get no body.
- **Requests signed for the store's own host:** refuse them. They are seal's, and whoever saw one could send it
  back to have the object opened.
- **Redirects:** a 503, as a client that followed one would send the store its plaintext.
- **CompleteMultipartUpload:** if the store no longer lists the parts, let it answer: the request may be a
  repeat of one that succeeded.

| Request header | Action |
|---|---|
| `Content-Type`, `Content-Encoding`, `Content-Language`, `Content-Disposition`, `Cache-Control`, `Expires`, `x-amz-meta-*` | Pass on, unencrypted |
| `If-Match`, `If-None-Match`, `If-Modified-Since`, `If-Unmodified-Since` on GET and HEAD | Pass on |
| `If-Match`, `If-None-Match` on PUT and CompleteMultipartUpload; `If-Match` on DELETE | Pass on |
| `x-amz-bypass-governance-retention` on DELETE, `x-amz-bucket-object-lock-enabled` on a new bucket | Pass on |
| Other `If-*` and `x-amz-*`, `Content-MD5`, `Content-Encoding: aws-chunked` | Refuse: ignoring one could change what the request means, as `x-amz-copy-source` makes a PUT a copy |
| Others, but for those of signatures, lengths and ranges | Drop |

Responses carry the store's headers, but for all that describe its connection (hop-by-hop ones). Lengths are the
plaintext's, and the store's checksums, which cover the ciphertext, are dropped, from bodies too.

Stricter than S3: a malformed or multiple `Range`, an empty condition, a repeated header, an object name of
only whitespace, and a new object whose name has a character that XML can't carry, such as most control
characters, are refused.

**Checksums:** seal doesn't support those a client sends or asks for. workerd has none, but many S3 SDKs
send them by default: set `AWS_REQUEST_CHECKSUM_CALCULATION` and `AWS_RESPONSE_CHECKSUM_VALIDATION` to
`when_required`.

## What it protects

**Snooping**, by anyone who can read the bucket: the provider, or whoever has leaked credentials.

- Hidden: object contents, and whether two objects are the same.
- Visible: object keys, metadata, content headers, sizes, part sizes, the seal key's number, and when each object, or
  range of it, is read and written.

**Mutation**, by anyone who can write to the bucket.

- Detected on read: contents that were altered, moved within or between objects, or mixed from
  different uploads, and a PUT that was cut short.
- Not detected:
  - an object deleted, or rolled back to an old version, workerd's deployments included;
  - altered metadata or content headers;
  - whole trailing parts dropped from a multipart object;
  - **conflicting parts**: if a client sends the same part number twice in one upload with different
    contents, the bucket can serve either copy, or a mix of their blocks. This is rare: a retry sends
    the same bytes, so its copies are identical, and separate PUTs and uploads never mix. To change
    a part's contents, start a new upload;
  - an upload that failed or was never completed, served as if it had succeeded;
  - false answers: sizes and names in HEAD and LIST, the total size in a range's `Content-Range`, and
    the results of conditional writes, so two nodes could both lead one Durable Object;
  - anything written with a seal key that has leaked, even a retired one;
  - objects of the same key swapped between two buckets that share a master secret.

## For apps

Use random R2 keys, and keep names in a Durable Object. Multipart parts must be equal multiples of
64 KiB, except the last. ETags aren't MD5s of the contents, and neither is `checksums.md5` in workerd's
R2 binding, which copies the ETag: use `sha256`. Presigned URLs and public buckets don't work: serve
files through a Worker.
