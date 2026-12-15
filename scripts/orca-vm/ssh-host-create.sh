#!/usr/bin/env bash
# Orca per-workspace env (SSH mode) create step for a persistent SSH host.
# stdout is reserved for the final recipe JSON; all progress goes to stderr.
# Values resolve env var -> scripts/orca-vm/ssh-host-state.json -> fallback.
# No secrets live here: Git auth uses credentials configured on the host itself.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
state_file="${ORCA_SSH_STATE_FILE:-$script_dir/ssh-host-state.json}"

json_value() {
  [ -f "$state_file" ] || return 0
  node -e 'const d=require(process.argv[1]); const v=d[process.argv[2]]; process.stdout.write(v==null?"":String(v))' "$state_file" "$1"
}
env_value() { # env_value <ENV_NAME> <stateKey> [fallback]
  local v="${!1:-}"
  [ -n "$v" ] || v="$(json_value "$2")"
  [ -n "$v" ] || v="${3:-}"
  printf '%s' "$v"
}

host="$(env_value ORCA_SSH_HOST host)"
ssh_port="$(env_value ORCA_SSH_PORT sshPort 22)"
ssh_username="$(env_value ORCA_SSH_USER sshUsername)"
identity_file="$(env_value ORCA_SSH_IDENTITY_FILE identityFile)"
jump_host="$(env_value ORCA_SSH_JUMP_HOST jumpHost)"
proxy_command="$(env_value ORCA_SSH_PROXY_COMMAND proxyCommand)"
project_root="$(env_value ORCA_SSH_PROJECT_ROOT projectRoot)"
repo_url="$(env_value ORCA_SSH_REPO_URL repoUrl https://github.com/xltxb/KiteTerm.git)"
repo_ref="$(env_value ORCA_SSH_REPO_REF repoRef main)"

missing=()
[ -n "$host" ] || missing+=("host (ORCA_SSH_HOST)")
[ -n "$ssh_username" ] || missing+=("sshUsername (ORCA_SSH_USER)")
[ -n "$project_root" ] || missing+=("projectRoot (ORCA_SSH_PROJECT_ROOT)")
if [ "${#missing[@]}" -gt 0 ]; then
  echo "ssh-host-create: missing required values: ${missing[*]}" >&2
  echo "Fill them in $state_file or export the env vars." >&2
  exit 1
fi
case "$project_root" in /*) ;; *) echo "projectRoot must be absolute: $project_root" >&2; exit 1 ;; esac
if [ -n "$jump_host" ] && [ -n "$proxy_command" ]; then
  echo "set jumpHost or proxyCommand, not both" >&2; exit 1
fi
# Expand a leading ~ in identity_file locally.
case "$identity_file" in "~/"*) identity_file="$HOME/${identity_file#\~/}" ;; esac

ssh_opts=(-p "$ssh_port" -o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=15)
[ -n "$identity_file" ] && ssh_opts+=(-i "$identity_file" -o IdentitiesOnly=yes)
[ -n "$jump_host" ] && ssh_opts+=(-J "$jump_host")
[ -n "$proxy_command" ] && ssh_opts+=(-o "ProxyCommand=$proxy_command")

echo "ssh-host-create: syncing $repo_url@$repo_ref into $ssh_username@$host:$project_root" >&2
remote_sync='set -euo pipefail
  export GIT_TERMINAL_PROMPT=0
  [ -d "$project_root/.git" ] || git clone "$repo_url" "$project_root"
  cd "$project_root" && git fetch origin "$repo_ref"
  if git diff --quiet && git diff --cached --quiet; then
    git checkout -B "$repo_ref" FETCH_HEAD
  else
    echo "primary checkout has local changes; leaving it as is" >&2
  fi'
ssh "${ssh_opts[@]}" "$ssh_username@$host" "$(printf \
  'project_root=%q repo_url=%q repo_ref=%q bash -lc %q' \
  "$project_root" "$repo_url" "$repo_ref" "$remote_sync")" >&2

node -e 'const [host,port,user,idf,jh,pc,root]=process.argv.slice(1);
  const target={ label:"kiteterm-ssh-host", host, port:Number(port), username:user };
  if(idf){ target.identityFile=idf; target.identitiesOnly=true; }
  if(jh) target.jumpHost=jh; if(pc) target.proxyCommand=pc;
  console.log(JSON.stringify({ schemaVersion:1, connection:{ type:"ssh", projectRoot:root, target } }))' \
  "$host" "$ssh_port" "$ssh_username" "$identity_file" "$jump_host" "$proxy_command" "$project_root"
