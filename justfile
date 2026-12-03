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
