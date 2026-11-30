#!/usr/bin/env bash
# Fork test fixture (specs/fork-rust-lsp.md "Plain CLI runs"): the smallest stdio language server. It speaks
# `Content-Length` framed JSON-RPC, answers `initialize` and `shutdown`, and leaves on `exit`. Only bash and the system's
# own tools, so it runs with bash 3.2 (macOS) and with the test container's bash 5.
# `$1` is a marker directory: the server writes its pid to `$1/server.pid` and every method it receives to
# `$1/methods.log`.
dir=$1
echo $$ > "$dir/server.pid"
re_id='"id":([0-9]+)'
re_method='"method":"([^"]+)"'
while IFS= read -r header; do
  header=${header%$'\r'}
  [[ -z $header ]] && continue
  [[ $header == Content-Length:* ]] || continue
  length=${header#Content-Length: }
  # The blank line that ends the header block.
  IFS= read -r blank
  body=$(dd bs=1 count="$length" 2>/dev/null)
  method=
  [[ $body =~ $re_method ]] && method=${BASH_REMATCH[1]}
  echo "$method" >> "$dir/methods.log"
  id=
  [[ $body =~ $re_id ]] && id=${BASH_REMATCH[1]}
  case $method in
    initialize) result='{"capabilities":{}}' ;;
    shutdown) result='null' ;;
    exit) exit 0 ;;
    *) result='null' ;;
  esac
  if [[ -n $id && -n $method ]]; then
    payload="{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":$result}"
    printf 'Content-Length: %s\r\n\r\n%s' "${#payload}" "$payload"
  fi
done
