#!/bin/sh
# A fake ct-agent for the connector supervisor's tests. It speaks the JSON
# lines of the fork's agent-json-output branch, reads its secrets from the
# descriptors it is given, and records what it saw in its working directory
# (the instance directory). Behaviour is chosen by marker files there:
#   hold-confirm     enroll waits until a "confirm" file appears
#   hold-configure   configure waits until a "configure-go" file appears
#   enroll-fail      enroll fails with confirm_timeout
#   already-serving  run stops at once with reason already_serving
#   slow-drain       run takes a second to stop after the drain signal
#   crash            run exits 1 after connecting
#   bad-version      run writes a line of protocol version 2
# Test fixture only: arguments come from the supervisor under test.
set -u
command=$1
shift
token_fd=""
key_fd=""
server=""
for arg in "$@"; do
  case "${previous:-}" in
    --token-fd) token_fd=$arg ;;
    --engine-key-fd) key_fd=$arg ;;
    --server) server=$arg ;;
  esac
  previous=$arg
done
read_fd() {
  [ -n "$1" ] || return 0
  eval "read -r value <&$1"
  printf '%s' "$value"
}
key=$(read_fd "$key_fd")
token=$(read_fd "$token_fd")
line() { printf '{"v":%s,"type":"%s","time":"2026-12-17T00:00:00.000Z"%s}\n' "${V:-1}" "$1" "${2:-}"; }
printf '%s\n' "$@" > "$command.args"

case "$command" in
  enroll)
    line confirm ',"confirm_code":"ABC-123","expires_at":"2026-12-17T00:10:00.000Z"'
    if [ -e enroll-fail ]; then
      line error ',"command":"enroll","error":"confirm_timeout","message":"nobody pressed Confirm","exit_code":5'
      exit 5
    fi
    if [ -e hold-confirm ]; then
      while [ ! -e confirm ]; do sleep 0.05; done
    fi
    [ -n "$key" ] || { line error ',"error":"usage","message":"no engine key"'; exit 2; }
    line enrolled ",\"box\":\"testbox\",\"server\":\"$server\",\"box_token\":\"ctt_secret_token\""
    ;;
  configure)
    if [ -e hold-configure ]; then
      while [ ! -e configure-go ]; do sleep 0.05; done
    fi
    [ -n "$key" ] || { line error ',"error":"usage","message":"no engine key"'; exit 2; }
    line configured ',"box":"testbox"'
    ;;
  run)
    printf '%s\n%s\n' "$token" "$key" > run.secrets
    starts=$(cat run.count 2>/dev/null || echo 0)
    echo $((starts + 1)) > run.count
    line starting ',"box":"testbox"'
    if [ -e already-serving ]; then
      line stopped ',"box":"testbox","reason":"already_serving"'
      exit 0
    fi
    if [ -e bad-version ]; then
      V=2 line starting
    fi
    trap 'n=$(cat hup.count 2>/dev/null || echo 0); echo $((n + 1)) > hup.count; line models_changed ",\"models\":[]"; line engine_detected ",\"engine\":{\"name\":\"Pumas\"},\"capabilities\":[\"chat\"]"' HUP
    trap 'line shutting_down ",\"mode\":\"drain\",\"in_flight\":0"; [ -e slow-drain ] && sleep 1; line stopped ",\"box\":\"testbox\",\"reason\":\"drained\""; exit 0' TERM
    trap 'line shutting_down ",\"mode\":\"abort\",\"in_flight\":0"; line stopped ",\"box\":\"testbox\",\"reason\":\"stopped\""; exit 0' INT
    line connected ',"box":"testbox","api":"x","models":[]'
    line call ',"endpoint":"/v1/chat/completions","outcome":"refused","status":403,"duration_ms":1,"surprise":true'
    echo "not json"
    if [ -e crash ]; then
      echo "ct-agent: starting the relay" >&2
      echo "ct-agent: gateway closed for token $token and key $key; giving up" >&2
      exit 1
    fi
    while :; do sleep 0.05; done
    ;;
esac
