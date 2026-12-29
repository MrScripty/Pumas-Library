#!/bin/sh
# A fake ct-agent for the connector supervisor's tests. It speaks the JSON
# lines of ct-agent at upstream main, e7ce08f (Community Tokens
# ADR 0038: one result or error line per one-shot command, exit codes 0, 1
# and 2, SIGTERM drains and SIGINT aborts), reads its secrets from the
# descriptors it is given, and records what it saw in its working directory
# (the instance directory). The real agent polls the engine's model list,
# so a signal Pumas should not send is recorded in signals.unexpected.
# Behaviour is chosen by marker files there:
#   hold-confirm     enroll waits until a "confirm" file appears
#   hold-configure   configure waits until a "configure-go" file appears
#   enroll-fail      enroll fails with confirm_timeout
#   enroll-refused   enroll fails with gateway_refused, before any confirmation
#   enroll-complains enroll writes an error line, and then succeeds all the same
#   enroll-stays     enroll creates "enrolled" once it has succeeded, and does not exit
#   quiet            run writes no line that does not decode
#   noise-first      run writes a line that does not decode before it connects
#   already-serving  run stops at once with reason already_serving
#   ignore-drain     run ignores every SIGTERM (drain.ignored), so only SIGKILL ends it
#   crash            run exits 1 after connecting
#   run-error        run logs a call on stderr, writes an error line with the code
#                    the file holds, and exits 1
#   update-notice    run says that an update is available, in the words the file holds
#   bad-version      run writes a line of protocol version 2
#   disconnect       run reports a disconnect with the reason the file holds
#                    (token_refused when disconnect-token exists too), then waits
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
echo $$ > "$command.pid"

case "$command" in
  enroll)
    if [ -e enroll-refused ]; then
      line error ',"error":"gateway_refused","message":"unknown enrollment code"'
      exit 1
    fi
    line confirm ',"confirm_code":"ABC-123","expires_at":"2026-12-17T00:10:00.000Z"'
    if [ -e enroll-fail ]; then
      echo "Waiting for Confirm on the page (up to 10 minutes)." >&2
      line error ',"error":"confirm_timeout","message":"nobody pressed Confirm"'
      exit 1
    fi
    if [ -e hold-confirm ]; then
      while [ ! -e confirm ]; do sleep 0.05; done
    fi
    [ -n "$key" ] || { line error ',"error":"usage","message":"no engine key"'; exit 2; }
    [ -e enroll-complains ] && line error ',"error":"slow","message":"nobody pressed Confirm yet"'
    line enrolled ",\"box\":\"testbox\",\"server\":\"$server\",\"api\":\"x\",\"config\":\"config.json\",\"box_token\":\"ctt_secret_token\""
    if [ -e enroll-stays ]; then
      : > enrolled
      while :; do sleep 0.05; done
    fi
    ;;
  configure)
    if [ -e hold-configure ]; then
      while [ ! -e configure-go ]; do sleep 0.05; done
    fi
    [ -n "$key" ] || { line error ',"error":"usage","message":"no engine key"'; exit 2; }
    line configured ',"box":"testbox","config":"config.json"'
    ;;
  run)
    printf '%s\n%s\n' "$token" "$key" > run.secrets
    starts=$(cat run.count 2>/dev/null || echo 0)
    echo $((starts + 1)) > run.count
    line starting ',"box":"testbox","server":"x","agent_version":"fake"'
    if [ -e already-serving ]; then
      line stopped ',"box":"testbox","reason":"already_serving"'
      exit 0
    fi
    if [ -e bad-version ]; then
      V=2 line starting
    fi
    trap 'echo HUP >> signals.unexpected' HUP
    trap 'echo QUIT >> signals.unexpected' QUIT
    if [ -e ignore-drain ]; then
      trap 'echo 1 > drain.ignored' TERM
    else
      trap 'line shutting_down ",\"mode\":\"drain\",\"in_flight\":0"; line stopped ",\"box\":\"testbox\",\"reason\":\"drained\""; exit 0' TERM
    fi
    trap 'line shutting_down ",\"mode\":\"abort\",\"in_flight\":0"; line stopped ",\"box\":\"testbox\",\"reason\":\"stopped\""; exit 0' INT
    line engine_detected ',"engine":{"name":"Pumas","url":"x"},"models":[],"capabilities":["chat"]'
    [ -e noise-first ] && echo "not json"
    line connected ',"box":"testbox","api":"x","models":[]'
    if [ -e update-notice ]; then
      line update_notice ",\"level\":\"advisory\",\"code\":\"update_available\",\"latest_version\":\"2\",\"message\":\"$(cat update-notice)\",\"update_command\":\"ct-agent update\""
    fi
    line call ',"endpoint":"/v1/chat/completions","outcome":"refused","status":403,"duration_ms":1,"surprise":true'
    [ -e quiet ] || echo "not json"
    if [ -e disconnect ]; then
      refused=false
      [ -e disconnect-token ] && refused=true
      line disconnected ",\"reason\":\"$(cat disconnect)\",\"was_connected\":true,\"token_refused\":$refused,\"retry_in_ms\":1000"
    fi
    if [ -e run-error ]; then
      echo "00:00:01 request 1 done: 200, 12 prompt + 3 completion tokens, 0.2 s" >&2
      code=$(cat run-error)
      line error ",\"error\":\"$code\",\"message\":\"the run ended with $code\""
      exit 1
    fi
    if [ -e crash ]; then
      echo "ct-agent: starting the relay" >&2
      echo "ct-agent: gateway closed for token $token and key $key; giving up" >&2
      exit 1
    fi
    while :; do sleep 0.05; done
    ;;
esac
