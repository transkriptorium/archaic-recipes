#!/usr/bin/env bash
# The builder and the publisher in containers, closed as a deployer closes them: read-only, no capabilities, no new privileges, a user of its own, limits on
# memory, processes and processors, and for the builder no way out. Needs docker, curl and jq; pulls registry:2 for a registry of its own.
# usage: images/tests/glue.sh [builder image] [publisher image], default: builds both. One line per test; exits with 1 when one failed.
set -uo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
id=glue-image-test-$$
work=$(mktemp -d)
failed=0
cleanup() {
  docker rm -f $id-builder $id-publisher $id-registry $id-function >/dev/null 2>&1
  docker network rm $id-closed $id-open >/dev/null 2>&1
  # what the builder wrote belongs to its own user, so root of a container clears it
  docker run --rm --user 0 -v "$work:/w" --entrypoint sh "$builder" -c 'rm -rf /w/*' >/dev/null 2>&1
  rm -rf "$work"
}
say() { # <name> <0 for good>
  if [ "$2" = 0 ]; then echo "ok   $1"; else echo "FAIL $1"; failed=1; fi
}
image() { docker build -q -f "$root/images/glue/Dockerfile" --target "$1" "$root"; }
builder=${1:-$(image builder)} && publisher=${2:-$(image publisher)} || exit 1
trap cleanup EXIT

# nothing_of_ours: a compiler can read what is in its image, so every file its user can read has an owner that is known
known='^/(usr/local/rustup|opt/glue/vendor)/|^/usr/local/bin/glue$'
# the settings and small programs of cargo and rustup
known+='|^/usr/local/cargo/(bin/|env)'
# written when Debian was installed and owned by no package: users and shells, the loader's cache, the names Docker writes, what is said at a login
known+='|^/etc/((passwd|group|subuid|subgid)-?|shells|environment|ld\.so\.cache|hostname|hosts|resolv\.conf|mtab|localtime|fstab|motd|profile|\.pwd\.lock|machine-id|nsswitch\.conf)$'
# what the packages note about themselves, how the base image sets up apt and dpkg, certificates, empty logs
known+='|^/etc/(apt/|dpkg/|ssl/certs|ca-certificates\.conf|pam\.d/common-[a-z-]*|rc[0-6S]\.d/|systemd/system/timers\.target\.wants/)|^/var/(lib/(dpkg|apt|systemd|pam|shells\.state|ucf)|cache/(debconf|ldconfig|apt)|log)'
# links that choose between programs (cc, awk), and those that keep an old place alive
known+='|^/etc/alternatives/|^/usr/bin/(awk|nawk|cc|c89|c99|c\+\+|pager|which)$|^/usr/lib/cpp$|^/usr/sbin/(rmt|policy-rc\.d)$|^/usr/local/man$|^/var/spool/mail$|^/\.dockerenv$'
left=$(docker run --rm --network none --user 2000000123:2000000123 --entrypoint sh "$builder" -c '
  cat /var/lib/dpkg/info/*.list | sort -u >/dev/shm/owned
  find / -xdev \( -type f -o -type l \) -readable 2>/dev/null | sort -u >/dev/shm/all
  # a package may name /lib/x for what is /usr/lib/x
  sed "s#^/\(lib\|bin\|sbin\|lib64\)/#/usr/\1/#" /dev/shm/owned | sort -u - /dev/shm/owned >/dev/shm/both
  comm -23 /dev/shm/all /dev/shm/both' | grep -Ev "$known")
[ -z "$left" ]; say nothing_of_ours $?
[ -z "$left" ] || echo "$left" | head -40

head -c 32 /dev/urandom | base64 >"$work/receipt"
mkdir "$work/work" && chmod 777 "$work/work" && chmod 644 "$work/receipt"
closed=(--read-only --cap-drop ALL --security-opt no-new-privileges)
docker network create --internal $id-closed >/dev/null && docker network create $id-open >/dev/null
docker run -d --name $id-builder --network $id-closed "${closed[@]}" --user 2000000123:2000000123 --memory 18432m --memory-swap 18432m --pids-limit 2048 \
  --cpus 4 -v "$work/work:/work" -v "$work/receipt:/run/secrets/receipt:ro" "$builder" 8000 >/dev/null
at() { docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$1"; }
b=http://$(at $id-builder):8000
for _ in $(seq 60); do curl -sf -m 2 "$b/health" >/dev/null && break; sleep 0.5; done
curl -sf -m 2 "$b/health" >/dev/null; say the_builder_starts_closed $?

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

# what a function finds when it looks for the builder's own things
cat >"$work/lib.rs" <<'RS'
use archaic_glue::GlueError;
use serde_json::{Value, json};
archaic_glue::params!();
#[archaic_glue::function(name = "probe_fn")]
pub fn run(paths: Value, _: &Params) -> Result<Value, GlueError> {
    let open = |p: &Value| std::fs::read(p.as_str().unwrap()).map(|b| b.len()).map_err(|e| e.kind().to_string());
    Ok(json!(paths.as_array().unwrap().iter().map(|p| format!("{:?}", open(p))).collect::<Vec<_>>()))
}
RS
files "$work/lib.rs" | jq '.files["Cargo.toml"] |= sub("\\[lints"; "serde_json.workspace = true\n\n[lints") | . + {captures: [{inputs: {paths:
  ["/run/secrets/receipt", "/work/glue/built", "/proc/1/environ", "/etc/passwd", "/opt/glue/vendor/Cargo.lock"]}, params: {factor: 1}, output: {}}]}' >"$work/body"
r=$(result replay "$work/body")
now=$(jq -c '.results[0].diff[0].now' <<<"$r")
[ "$(grep -o 'permission denied' <<<"$now" | wc -l)" = 5 ]; say a_function_reads_nothing_of_the_builder $?
[ "$(grep -o 'permission denied' <<<"$now" | wc -l)" = 5 ] || echo "$r" | cut -c1-1500

# more memory than there is, in the compiler: the build ends, the container does not
{ echo '#![recursion_limit = "1000000"]'; cat "$t/lib.rs"; echo 'macro_rules! m { ($($t:tt)*) => { m! { $($t)* $($t)* } } } m! { a b }'; } |
  sed 's/{name}/probe_fn/; /^\/\/! /d' >"$work/lib.rs"
files "$work/lib.rs" >"$work/body"
r=$(result build "$work/body")
[ "$(jq .ok <<<"$r")" = false ] && [ "$(docker inspect -f '{{.State.Running}} {{.RestartCount}}' $id-builder)" = "true 0" ]; say a_greedy_build_ends_alone $?
sed 's/{name}/probe_fn/; s/as sure as it was/still as sure as it was/' "$t/lib.rs" >"$work/lib.rs"
files "$work/lib.rs" >"$work/body"
[ "$(result build "$work/body" | jq .ok)" = true ]; say the_next_build_works $?

# from inside no address outside, by the network and not by the walls: this is the builder's own process
! docker exec $id-builder sh -c 'exec 3<>/dev/tcp/1.1.1.1/443' 2>/dev/null && ! docker exec $id-builder bash -c 'timeout 3 bash -c "exec 3<>/dev/tcp/1.1.1.1/443"' 2>/dev/null
say the_builder_has_no_way_out $?

# the publisher, a registry, and the function as a service
docker run -d --name $id-registry --network $id-open -p 127.0.0.1::5000 registry:2 >/dev/null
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
[ "$(curl -s -o /dev/null -w '%{http_code}' -H "X-Receipt: $receipt" --data-binary @"$work/other" "$p/publish")" = 403 ]; say another_program_is_refused $?

# the same image from this machine's side of the registry, as a service without a way out
ref=$(docker port $id-registry 5000/tcp | head -1)/archaic/glue-probe-fn@${ref##*@}
docker run -d --name $id-function --network $id-closed "${closed[@]}" --user 2000000125:2000000125 --memory 2304m --memory-swap 2304m --pids-limit 256 --cpus 1 \
  "$ref" 8000 >/dev/null 2>&1
f=http://$(at $id-function):8000
for _ in $(seq 60); do curl -sf -m 2 "$f/health" >/dev/null && break; sleep 0.5; done
page='{"page":{"lines":[{"id":"l1","words":[{"readings":[{"slot":0,"text":"a","wc":0.8}]}]}]}}'
[ "$(curl -s -m 20 -H 'X-Params: {"factor":0.5}' -d "$page" "$f/run" | jq '.page.lines[0].words[0].readings[0].wc')" = 0.4 ]; say the_image_answers_closed $?
[ "$(curl -s "$f/health" | jq -r .fingerprint)" = "$print" ]; say it_says_its_fingerprint $?
docker inspect -f '{{index .Config.Labels "archaic-deploy.service"}}' "$ref" | jq -e '.schema == 1 and .memory.cpu.ram_mib == 2304' >/dev/null
say its_label_says_its_memory $?
docker rm -f $id-function >/dev/null 2>&1; docker rmi "$ref" >/dev/null 2>&1

mib() { echo $(($(docker image inspect -f '{{.Size}}' "$1") >> 20)); }
[ "$(mib "$publisher")" -lt 40 ] && [ "$(mib "$builder")" -lt 500 ]; say "sizes as pulled: builder $(mib "$builder") MiB, publisher $(mib "$publisher") MiB" $?
exit $failed
