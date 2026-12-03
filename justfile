# List all recipes
default:
    @just --list

# Build the UI (wasm) into ui/dist; the server embeds it
ui:
    cd ui && trunk build --release

# Run the server on this machine (offline output unless DISCOPULT_UART is set)
run: ui
    cargo run -p discopult

# UI with live reload on :3000, proxying /ws to a running server on :8080
dev-ui:
    cd ui && trunk serve

# Cross-build for the Pi (discobox), copy binary + fixtures/projects over and run it there; Ctrl-C stops it
# QLC+ is paused meanwhile (it holds the UART) and the web port opened; both undone on exit
pi host="10.43.0.1" uart="/dev/ttyAMA0" port="8080" data="/var/lib/discopult":
    #!/usr/bin/env bash
    set -euo pipefail
    path=$(nix build .#pi --no-link --print-out-paths)
    nix copy --to ssh://{{host}} "$path"
    # fixtures: the repo wins. projects: the Pi wins (it records scenes), only new ones are copied
    tar -c fixtures | ssh {{host}} "sudo mkdir -p {{data}} && sudo tar -x --no-same-owner -C {{data}}"
    tar -c projects | ssh {{host}} "sudo tar -x --no-same-owner --skip-old-files -C {{data}}"
    rule="nixos-fw -p tcp --dport {{port}} -j nixos-fw-accept"
    ssh {{host}} "sudo systemctl stop qlcplus && sudo iptables -I $rule"
    trap "ssh {{host}} 'sudo iptables -D $rule; sudo systemctl start qlcplus'" EXIT
    # shortcut: runs as root because guif isn't in dialout on discobox; drop sudo once it is
    ssh -t {{host}} sudo env DISCOPULT_UART={{uart}} DISCOPULT_ADDR=0.0.0.0:{{port}} DISCOPULT_DATA={{data}} "$path/bin/discopult"

# Copy the projects (patch + recorded scenes) from the Pi into the repo; overwrites local projects/
pull host="10.43.0.1" data="/var/lib/discopult":
    ssh {{host}} "sudo tar -c -C {{data}} projects" | tar -x
    git status --short projects

# Overwrite one project on the Pi with the repo version; scenes recorded on the Pi since the last pull are lost
push-project name host="10.43.0.1" data="/var/lib/discopult":
    tar -c projects/{{name}}.toml | ssh {{host}} "sudo tar -x --no-same-owner -C {{data}}"
