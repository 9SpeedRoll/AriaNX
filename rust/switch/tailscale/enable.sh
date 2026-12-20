#!/usr/bin/env bash
# Source after switch/tls/enable.sh. Only the isolated app workspace gets
# this feature, its path dependency and the additional locked packages.
enable_switch_tailscale() {
    local app="${args[1]%/crates/client/Cargo.toml}" ts=switch/tailscale i
    if command -v cygpath >/dev/null; then app=$(cygpath -u "$app"); fi
    [[ "$app" == "$cache"/tls-*/app && -f "$app/Cargo.lock" ]] || {
        echo "Tailscale requires the staged Switch TLS workspace" >&2
        return 1
    }
    test -f "$ts/target/tsnx/Cargo.toml" || bash "$ts/prepare.sh"
    # On a clean machine first populate Cargo's cache from the two locked
    # graphs, without enabling the provider in the ordinary client workspace.
    rustup run "$nightly" cargo tree "${args[@]}" --edges normal --prefix none >/dev/null
    rustup run "$nightly" cargo tree --manifest-path "$ts/Cargo.toml" --locked --features live \
        -Zjson-target-spec --target "$(native_path "$std/switch/$target.json")" \
        --edges normal --prefix none >/dev/null
    mkdir -p "$app/$ts"
    tar -cf - "$ts/Cargo.toml" "$ts/src" "$ts/target/tsnx" | tar -xf - -C "$app"
    sed -i '/^\[workspace\]$/a exclude = ["switch/tailscale"]' "$app/Cargo.toml"
    sed -i '/^\[features\]$/a switch-tailscale = ["dep:artemis-tsnx", "artemis-remote/switch-stream-ports"]' "$app/crates/client/Cargo.toml"
    cat >> "$app/crates/client/Cargo.toml" <<'TOML'

[dependencies.artemis-tsnx]
path = "../../switch/tailscale"
optional = true
features = ["live"]
TOML
    args+=(--features switch-tailscale)
    # Resolve the union from local metadata, then reject every package absent
    # from the two checked-in locks before the normal --locked build.
    cp "$app/Cargo.lock" "$app/registry.lock"
    perl "$ts/lock.pl" seed "$app/registry.lock" "$ts/Cargo.lock" > "$app/Cargo.lock"
    local resolve=("${args[@]}")
    for i in "${!resolve[@]}"; do
        if [[ ${resolve[i]} == --locked ]]; then resolve[i]=--offline; fi
    done
    rustup run "$nightly" cargo tree "${resolve[@]}" --edges normal --prefix none >/dev/null
    perl "$ts/lock.pl" check "$app/registry.lock" "$ts/Cargo.lock" "$app/Cargo.lock"
}
enable_switch_tailscale
