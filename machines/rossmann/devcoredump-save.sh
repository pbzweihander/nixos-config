#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C
umask 077
dev=$1
out=$2
device=$(readlink -f "$dev/failing_device")
[[ $(basename "$(readlink -f "$device/driver")") == amdgpu ]] || exit 0
exec 9>"$out/.lock"
flock 9
stamp=$(date -u +%Y%m%dT%H%M%S.%NZ)
base="$out/$stamp-$(basename "$dev")"
trap 'rm -f "$base.bin.zst.tmp" "$base.txt.tmp"' EXIT
{
  printf 'timestamp=%s\nkernel=%s\ndevice=%s\n' "$stamp" "$(uname -r)" "$device"
  for fw in "$device"/fw_version/*; do
    [[ -f $fw ]] || continue
    printf '%s=' "$(basename "$fw")"
    cat "$fw"
    printf '\n'
  done
} > "$base.txt.tmp"
zstd -q -c < "$dev/data" > "$base.bin.zst.tmp"
mv "$base.txt.tmp" "$base.txt"
mv "$base.bin.zst.tmp" "$base.bin.zst"
sync -f "$out"
# devcoredump data write releases the kernel snapshot; never release on copy failure.
printf '1' > "$dev/data"
shopt -s nullglob
dumps=("$out"/*.bin.zst)
for ((i=0; i<${#dumps[@]}-10; i++)); do
  rm -- "${dumps[i]}" "${dumps[i]%.bin.zst}.txt"
done
