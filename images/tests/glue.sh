#!/usr/bin/env bash
# The builder and the publisher in containers, closed as a deployer closes them: read-only, no capabilities, no new privileges, a user of its own, limits on
# memory, processes and processors, and for the builder no way out. Needs docker, curl and jq, and pulls a registry of its own.
# usage: images/tests/glue.sh [builder image] [publisher image], default: builds both. One line per test; exits with 1 when one failed.
set -uo pipefail
# version 2 of the distribution's own registry
registry=registry@sha256:a3d8aaa63ed8681a604f1dea0aa03f100d5895b6a58ace528858a7b332415373
root=$(cd "$(dirname "$0")/../.." && pwd)
id=glue-image-test-$$
work=$(mktemp -d)
failed=0
cleanup() {
  docker rm -f -v $id-builder $id-publisher $id-registry $id-function $id-small >/dev/null 2>&1
  docker network rm $id-closed $id-open >/dev/null 2>&1
  # only what this script has built, by the names it gave
  docker rmi $id:builder $id:publisher >/dev/null 2>&1
  rm -rf "$work"
}
trap cleanup EXIT
say() { # <name> <0 for good>
  if [ "$2" = 0 ]; then echo "ok   $1"; else echo "FAIL $1"; failed=1; fi
}
# a test that something can NOT be done says nothing about a container that is not there
up() { [ "$(docker inspect -f '{{.State.Running}} {{.RestartCount}}' "$1" 2>/dev/null)" = "true 0" ]; }
image() { docker build -q -t "$id:$1" -f "$root/images/glue/Dockerfile" --target "$1" "$root"; }
builder=${1:-} publisher=${2:-}
[ -n "$builder" ] || { image builder >/dev/null && builder=$id:builder; } || exit 1
[ -n "$publisher" ] || { image publisher >/dev/null && publisher=$id:publisher; } || exit 1

# nothing_of_ours: a compiler can read what is in its image. The layers of the base are the base's own, by their digests; whatever the others hold is unpacked and
# compared file by file, whoever may read it.
added() { # <image> <its base> <folder>: unpacks what the image has beside its base, and prints the names
  local base n=0 layer
  docker image inspect "$2" >/dev/null 2>&1 || docker pull -q "$2" >/dev/null || return 1
  base=$(docker image inspect -f '{{range .RootFS.Layers}}{{println .}}{{end}}' "$2" | sed '/^$/d')
  [ -n "$base" ] && [ "$(docker image inspect -f '{{range .RootFS.Layers}}{{println .}}{{end}}' "$1" | head -n "$(wc -l <<<"$base")")" = "$base" ] || return 1
  mkdir -p "$3/saved" "$3/root" && docker save "$1" | tar -x -C "$3/saved" || return 1
  for layer in $(jq -r '.[0].Layers[]' "$3/saved/manifest.json"); do
    n=$((n + 1))
    [ $n -le "$(wc -l <<<"$base")" ] && continue
    tar -tf "$3/saved/$layer" | grep -v '/$'
    tar -x --no-same-owner --no-same-permissions -C "$3/root" -f "$3/saved/$layer" || return 1
  done
  rm -rf "$3/saved"
}
# the bases as the Dockerfile names them
base_of() { sed -n "s/^FROM \([^ ]*\) AS $1\$/\1/p" "$root/images/glue/Dockerfile"; }
ours=$(added "$builder" "$(base_of builder)" "$work/b") && [ -n "$ours" ]; readable=$?
other=$(
  grep -Ev '^(usr/local/bin/glue$|opt/glue/vendor/)' <<<"$ours"
  v=$work/b/root/opt/glue/vendor
  cd "$v" || { echo "no $v"; exit; }
  find . -maxdepth 1 -mindepth 1 | grep -Ev '^\./(Cargo\.lock|Cargo\.toml|config\.toml|own|sources)$'
  find sources -maxdepth 1 -mindepth 1 ! -type d
  # our own crates, as they are in this repository
  find own -maxdepth 2 -mindepth 1 | grep -Ev '^own/0(/Cargo\.toml|/crates)?$'
  for c in own/0/crates/*; do diff -r "$c" "$root/crates/${c##*/}" 2>&1; done
  # those of the registry, by the sums of our lock file and of the crate itself
  for c in sources/*/; do
    grep -q "$(jq -r .package "$c/.cargo-checksum.json")" "$root/Cargo.lock" || echo "$c: not in Cargo.lock"
    (cd "$c" && jq -r '.files | to_entries[] | "\(.value)  \(.key)"' .cargo-checksum.json | sha256sum -c --quiet 2>&1)
    diff <(jq -r '.files | keys[]' "$c/.cargo-checksum.json" | sort) <(cd "$c" && find . -type f -o -type l | sed 's#^\./##' | grep -v '^\.cargo-checksum\.json$' | sort)
  done
)
[ $readable = 0 ] && [ -z "$other" ]; say nothing_of_ours $?
[ -z "$other" ] || echo "$other" | head -40
[ "$(added "$publisher" "$(base_of publisher)" "$work/p")" = glue ]; say the_publisher_is_one_program $?
rm -rf "$work/b" "$work/p"

head -c 32 /dev/urandom | base64 >"$work/receipt"
chmod 644 "$work/receipt"
closed=(--read-only --cap-drop ALL --security-opt no-new-privileges)
docker network create --internal $id-closed >/dev/null && docker network create $id-open >/dev/null
folder() { echo "/work:rw,$1,nosuid,nodev,size=$2,mode=0700,uid=2000000123,gid=2000000123"; }
docker run -d --name $id-builder --network $id-closed "${closed[@]}" --user 2000000123:2000000123 --memory 18944m --memory-swap 18944m --pids-limit 2048 \
  --cpus 4 --tmpfs "$(folder exec 2048m)" -v "$work/receipt:/run/secrets/receipt:ro" "$builder" 8000 >/dev/null
at() { docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$1"; }
b=http://$(at $id-builder):8000
for _ in $(seq 60); do curl -sf -m 2 "$b/health" >/dev/null && break; sleep 0.5; done
curl -sf -m 2 "$b/health" >/dev/null; say the_builder_starts_closed $?
gateway=$(docker network inspect -f '{{range .IPAM.Config}}{{.Gateway}}{{end}}' $id-closed)

t=$root/crates/archaic-glue-cli/templates
files() { # <file with src/lib.rs>
  jq -n --rawfile lib "$1" --rawfile toml "$t/Cargo.toml.txt" --rawfile schema "$t/params.schema.json" \
    '{files: {"src/lib.rs": $lib, "Cargo.toml": ($toml | gsub("{kebab}"; "probe-fn")), "params.schema.json": $schema}}'
}
result() { # <path> <body file>: the data of the event `result`
  curl -s -m 400 --data-binary @"$2" -H 'Content-Type: application/json' "$b/$1" | tee "$work/events" | sed -n '/^event: result/,/^data: /s/^data: //p'
}
sed 's/{name}/probe_fn/' "$t/lib.rs" >"$work/lib.rs"
files "$work/lib.rs" >"$work/body"
r=$(result build "$work/body")
[ "$(jq .ok <<<"$r")" = true ]; say a_function_is_built $?
[ "$(jq .ok <<<"$r")" = true ] || { echo "$r"; tail -c 1500 "$work/events"; docker logs $id-builder 2>&1 | tail -5; }
print=$(jq -r .fingerprint <<<"$r")

# what a function finds when it looks for the builder's own things, and for a way out: outside, the machine itself, the address clouds use, a name, the builder
cat >"$work/lib.rs" <<'RS'
use archaic_glue::GlueError;
use serde_json::{Value, json};
archaic_glue::params!();
#[archaic_glue::function(name = "probe_fn")]
pub fn run(tries: Value, _: &Params) -> Result<Value, GlueError> {
    let one = |t: &str| {
        if t.starts_with('/') {
            std::fs::read(t).map(|b| b.len().to_string())
        } else {
            std::net::TcpStream::connect(t).map(|_| "connected".to_string())
        }
    };
    let said = tries.as_array().unwrap().iter().map(|t| one(t.as_str().unwrap()).unwrap_or_else(|e| format!("no: {}", e.kind())));
    Ok(json!(said.collect::<Vec<_>>()))
}
RS
tries='["/run/secrets/receipt", "/work/glue", "/proc/1/environ", "/etc/passwd", "/opt/glue/vendor/Cargo.lock", "1.1.1.1:443", "'$gateway':22", "169.254.169.254:80", "example.com:80", "127.0.0.1:8000"]'
files "$work/lib.rs" | jq --argjson t "$tries" '.files["Cargo.toml"] |= sub("\\[lints"; "serde_json.workspace = true\n\n[lints")
  | . + {captures: [{inputs: {tries: $t}, params: {factor: 1}, output: {}}]}' >"$work/body"
r=$(result replay "$work/body")
r+=$(sed -n '/^event: page/,/^data: /s/^data: //p' "$work/events")
now=$(sed -n '/^event: page/,/^data: /s/^data: //p' "$work/events" | jq -c '.diff[0].now')
[ "$(grep -o '"no: ' <<<"$now" | wc -l)" = 10 ]; say a_function_reads_and_reaches_nothing $?
[ "$(grep -o '"no: ' <<<"$now" | wc -l)" = 10 ] || echo "$r" | cut -c1-1500

# more memory than there is, in the compiler: the build ends, the container does not
{ echo '#![recursion_limit = "1000000"]'; cat "$t/lib.rs"; echo 'macro_rules! m { ($($t:tt)*) => { m! { $($t)* $($t)* } } } m! { a b }'; } |
  sed 's/{name}/probe_fn/; /^\/\/! /d' >"$work/lib.rs"
files "$work/lib.rs" >"$work/body"
r=$(result build "$work/body")
[ "$(jq .ok <<<"$r")" = false ] && up $id-builder; say a_greedy_build_ends_alone $?
sed 's/{name}/probe_fn/; s/as sure as it was/still as sure as it was/' "$t/lib.rs" >"$work/lib.rs"
files "$work/lib.rs" >"$work/body"
[ "$(result build "$work/body" | jq .ok)" = true ]; say the_next_build_works $?

# what was cut off is gone from the list of processes too, or the builder is full after some hours
dead=$(docker exec $id-builder sh -c 'cat /proc/[0-9]*/stat 2>/dev/null | grep -c ") Z "')
[ "$dead" = 0 ]; say nothing_dead_is_left $?

# The builder's own process, so by the network and not by the walls. The machine itself is on that network, and only its firewall keeps it from there.
reach() { docker exec $id-builder bash -c "timeout 3 bash -c 'exec 3<>/dev/tcp/$1'" 2>/dev/null; }
up $id-builder && reach 127.0.0.1/8000 && ! reach 1.1.1.1/443 && ! reach 169.254.169.254/80; say the_builder_has_no_way_out $?

# a folder that is full, and one that runs nothing
small() { # <name> <options of the folder>
  docker rm -f -v $id-small >/dev/null 2>&1
  docker run -d --name $id-small --network $id-closed "${closed[@]}" --user 2000000123:2000000123 --memory 4096m --memory-swap 4096m --pids-limit 2048 --cpus 4 \
    --tmpfs "$1" -v "$work/receipt:/run/secrets/receipt:ro" "$builder" 8000 >/dev/null
}
small "$(folder exec 24m)"
main=$b && b=http://$(at $id-small):8000
for _ in $(seq 60); do curl -sf -m 2 "$b/health" >/dev/null && break; sleep 0.5; done
r=$(result build "$work/body"); b=$main
[[ $(jq -r .error <<<"$r") == *"no room left"* ]]; say a_full_folder_is_not_the_codes_fault $?
[[ $(jq -r .error <<<"$r") == *"no room left"* ]] || echo "$r" | cut -c1-600
small "$(folder noexec 2048m)"
for _ in $(seq 30); do up $id-small || break; sleep 0.5; done
! up $id-small && docker logs $id-small 2>&1 | grep -q noexec; say a_folder_that_runs_nothing_is_refused $?

# the publisher, a registry, and the function as a service
docker run -d --name $id-registry --network $id-open -p 127.0.0.1::5000 --memory 512m --memory-swap 512m --pids-limit 256 "$registry" >/dev/null
docker run -d --name $id-publisher --network $id-open "${closed[@]}" --user 2000000124:2000000124 --memory 512m --memory-swap 512m --pids-limit 128 --cpus 1 \
  -v "$work/receipt:/run/secrets/receipt:ro" "$publisher" --registry "$(at $id-registry):5000/archaic" --plain-http 8000 >/dev/null
p=http://$(at $id-publisher):8000
for _ in $(seq 60); do curl -sf -m 2 "$p/health" >/dev/null && curl -sf -m 2 "http://$(at $id-registry):5000/v2/" >/dev/null && break; sleep 0.5; done
curl -s -D "$work/head" -o "$work/program" "$b/program/$print"
receipt=$(sed -n 's/^x-receipt: //Ip' "$work/head" | tr -d '\r')
r=$(curl -s -m 200 -H "X-Receipt: $receipt" --data-binary @"$work/program" "$p/publish")
ref=$(jq -r .image <<<"$r")
[[ $ref == *"/archaic/glue-probe-fn@sha256:"* ]]; say a_program_becomes_an_image $?
[[ $ref == *"@sha256:"* ]] || { echo "$r"; docker logs $id-publisher 2>&1 | tail -3; }
head -c 100 "$work/program" >"$work/other"
r=$(curl -s -m 200 -H "X-Receipt: $receipt" --data-binary @"$work/other" "$p/publish")
[[ $r == *"not the one of the receipt"* ]]; say another_program_is_refused $?

# the same image from this machine's side of the registry, as a service without a way out
ref=$(docker port $id-registry 5000/tcp | head -1)/archaic/glue-probe-fn@${ref##*@}
docker run -d --name $id-function --network $id-closed "${closed[@]}" --user 2000000125:2000000125 --memory 2304m --memory-swap 2304m --pids-limit 256 --cpus 1 \
  "$ref" 8000 >/dev/null 2>&1
f=http://$(at $id-function):8000
for _ in $(seq 60); do curl -sf -m 2 "$f/health" >/dev/null && break; sleep 0.5; done
page='{"page":{"lines":[{"id":"l1","words":[{"readings":[{"slot":0,"text":"a","wc":0.8}]}]}]}}'
[ "$(curl -s -m 20 -H 'X-Params: {"factor":0.5}' -d "$page" "$f/run" | jq '.page.lines[0].words[0].readings[0].wc')" = 0.4 ]; say the_image_answers_closed $?
[ "$(curl -s "$f/health" | jq -r .fingerprint)" = "$print" ] && [[ $print == sha256:* ]]; say it_says_its_fingerprint $?
docker inspect -f '{{index .Config.Labels "archaic-deploy.service"}}' "$ref" | jq -e '.schema == 1 and .memory.cpu.ram_mib == 2304' >/dev/null
say its_label_says_its_memory $?

# Started by somebody who leaves a wall out, or by a deployer that has never heard of them, each image says which one is missing and ends.
# usage: refuses <image> <word it says> <options of docker run>
refuses() {
  local image=$1 word=$2 said
  shift 2
  said=$(timeout 120 docker run --rm "$@" "$image" "${args[@]}" 2>&1)
  local code=$?
  # one that has started does not end by itself; Docker alone can take half a minute on a busy machine
  [ $code = 124 ] && said="it did not end: $said"
  [[ $code != 0 && $said == *"this container is not closed: "*"$word"* ]] || { echo "$image without '$word', exit $code: $said" | cut -c1-400; return 1; }
}
rest=(--user 2000000125:2000000125 --memory 2304m --memory-swap 2304m --pids-limit 256)
ro=(--read-only) caps=(--cap-drop ALL) nnp=(--security-opt no-new-privileges)
key=(-v "$work/receipt:/run/secrets/receipt:ro" --tmpfs "$(folder exec 64m)")
all=0
for one in "$ref" "$builder" "$publisher"; do
  more=() net=(--network $id-closed) args=(8000)
  [ "$one" = "$publisher" ] && args=(--registry registry.example/archaic 8000)
  [ "$one" = "$ref" ] || more=("${key[@]}")
  refuses "$one" "capabilities" "${rest[@]}" "${ro[@]}" "${nnp[@]}" "${net[@]}" "${more[@]}" || all=1
  refuses "$one" "more rights" "${rest[@]}" "${ro[@]}" "${caps[@]}" "${net[@]}" "${more[@]}" || all=1
  refuses "$one" "can be written" "${rest[@]}" "${caps[@]}" "${nnp[@]}" "${net[@]}" "${more[@]}" || all=1
  refuses "$one" "memory has no limit" --user 2000000125:2000000125 --pids-limit 256 "${closed[@]}" "${net[@]}" "${more[@]}" || all=1
  refuses "$one" "it may swap" --user 2000000125:2000000125 --memory 2304m --pids-limit 256 "${closed[@]}" "${net[@]}" "${more[@]}" || all=1
  refuses "$one" "processes have no limit" --user 2000000125:2000000125 --memory 2304m --memory-swap 2304m --pids-limit -1 "${closed[@]}" "${net[@]}" "${more[@]}" || all=1
  [ "$one" = "$publisher" ] || refuses "$one" "leads out" "${rest[@]}" "${closed[@]}" --network $id-open "${more[@]}" || all=1
done
say no_image_starts_without_its_walls $all
docker rm -f $id-function >/dev/null 2>&1; docker rmi "$ref" >/dev/null 2>&1

mib() { echo $(($(docker image inspect -f '{{.Size}}' "$1") >> 20)); }
[ "$(mib "$publisher")" -lt 40 ] && [ "$(mib "$builder")" -lt 500 ]; say "sizes as pulled: builder $(mib "$builder") MiB, publisher $(mib "$publisher") MiB" $?
exit $failed
