# What the suite can't see: that the store holds only ciphertext, and that seal refuses it once
# changed. usage: tamper.sh <directory of this script>, in an empty directory
set -eu
source "$1/common.sh"
trap 'kill $(jobs -p) 2> /dev/null || true' EXIT
start 7110 7210

s3() {
  curl --silent --show-error --user client:client-secret --aws-sigv4 aws:amz:us-east-1:s3 "$@"
}
url=http://127.0.0.1:7210/bucket
fail() { echo "FAIL: $*" >&2; exit 1; }
refused() { ! s3 --fail --output /dev/null "$@" 2> /dev/null || fail "read $*"; }

s3 --fail --request PUT "$url"
# Three full blocks and a short one, with a line that must not appear in the store.
yes 'attack at dawn' | head -c 200000 > plain
for name in a b; do s3 --fail --upload-file plain "$url/$name"; done

grep -q PUT store.log || fail "the store saw no PUT"
if grep -rqa 'attack' store meta; then fail "plaintext in the store"; fi
[[ $(stat -c %s store/bucket/a) == $((200000 + 4 * 67)) ]] || fail "unexpected stored size"
if cmp -s store/bucket/a store/bucket/b; then fail "equal objects are stored alike"; fi

s3 --fail "$url/a" | cmp - plain
s3 --fail --range 65530-131080 "$url/a" | cmp - <(tail -c +65531 plain | head -c 65551)
s3 --fail --range -70000 "$url/a" | cmp - <(tail -c 70000 plain)
s3 --fail --head "$url/a" | grep -qi '^content-length: 200000' || fail "HEAD's length"

# A body that isn't the one signed for, which shows only at its end.
wrong=$(sha256sum < /dev/null | cut -d ' ' -f 1)
refused --header "x-amz-content-sha256: $wrong" --upload-file plain "$url/wrong"
[[ ! -e store/bucket/wrong ]] || fail "stored a body that doesn't match its signed hash"

cp store/bucket/a original
block=65603
flip() { # <offset>
  cp original store/bucket/a
  local byte
  byte=$(od -An -tu1 -j "$1" -N 1 original)
  printf "%b" "\\x$(printf %02x $((byte ^ 1)))" | dd of=store/bucket/a bs=1 seek="$1" conv=notrunc status=none
}
# In the first block's header, its ciphertext, and a later block.
for offset in 5 1000 $((2 * block + 1000)); do
  flip "$offset"
  refused "$url/a"
done
# Blocks before the changed one are still good.
s3 --fail --range 0-9 "$url/a" | cmp - <(head -c 10 plain)
refused --range 131072-131080 "$url/a"

# Two blocks swapped.
{ head -c $block original
  tail -c +$((2 * block + 1)) original | head -c $block
  tail -c +$((block + 1)) original | head -c $block
  tail -c +$((3 * block + 1)) original; } > store/bucket/a
refused "$url/a"
# Cut short after a whole block.
head -c $((2 * block)) original > store/bucket/a
refused "$url/a"
# Another object's contents, and what seal never wrote.
cp original store/bucket/b
refused "$url/b"
head -c 200268 plain > store/bucket/b
refused "$url/b"
# Restored, to be sure that the refusals were for the changes.
cp original store/bucket/a
s3 --fail "$url/a" | cmp - plain
echo "tampering is refused"
