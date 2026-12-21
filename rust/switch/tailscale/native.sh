#!/usr/bin/env bash
# Source from package.sh only for opt-in client builds, after cflags and out.
bash tailscale/prepare.sh
"$arm-gcc" "${cflags[@]}" -c tailscale/target/tsnx/native/driver/tsnx_ssl.c -o "$out-tsnx-ssl.o"
"$arm-gcc" "${cflags[@]}" -c tailscale/udp.c -o "$out-tsnx-udp.o"
media_objects+=("$out-tsnx-ssl.o" "$out-tsnx-udp.o")
