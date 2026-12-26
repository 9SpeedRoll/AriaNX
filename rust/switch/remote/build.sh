#!/usr/bin/env bash
# Runs in a subshell from native.sh, in a fresh tree for every build.
repo=$(cd ../.. && pwd)
tmp=$(mktemp -d "$remote_cache/stage-XXXXXXXX")
echo "Staging native VPN backends in $tmp"
mkdir -p "$tmp"/{sources/library,standalone/library/lwip,fork/{cmake,patches,lib}}
git -c core.autocrlf=false -C "$remote_nb" archive "$remote_nb_rev" Makefile handle_full.c socket_fixed.c include source | tar -xf - -C "$tmp/sources"
git -c core.autocrlf=false -C "$remote_wg" archive "$remote_wg_rev" Makefile include src library/crypto lwip-relay | tar -xf - -C "$tmp/standalone"
git -c core.autocrlf=false -C "$remote_lwip" archive "$remote_lwip_rev" src | tar -xf - -C "$tmp/standalone/library/lwip"
cp -R "$tmp/standalone" "$tmp/sources/library/wg-nx"
cp -R "$repo/lib/netbird" "$tmp/fork/lib/"
cp "$repo/cmake/NetBirdCurrentRelayCompat.cmake" "$tmp/fork/cmake/"
for patch in "$repo"/patches/netbird-switch-*.patch; do
    sed 's/\r$//' "$patch" > "$tmp/fork/patches/${patch##*/}"
done
# Reuse the fork's checked staging transformations, tolerating CRLF in
# ice.patch. Windows bare-metal gcc does not accept the Makefile's -mtp=soft.
backend="$repo/cmake/NetBirdBackend.cmake"
grep -q '^find_program(_make_exe ' "$backend"
sed -e '/^find_program(_make_exe /,$d' -e 's/ apply ice.patch/ apply --ignore-space-change ice.patch/' \
    "$backend" > "$tmp/fork/cmake/stage.cmake"
cd "$tmp"
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.autocrlf GIT_CONFIG_VALUE_0=false
cmake -DNETBIRD_SRC=sources -DNETBIRD_STAGE=netbird-switch -DNETBIRD_AR="$arm-ar" \
    -DNETBIRD_NM="$arm-nm" -DNETBIRD_OBJCOPY="$arm-objcopy" -P fork/cmake/stage.cmake
perl "$remote_dir/abi.pl" "$repo/rust/crates/remote/src/adapters/native.rs" > abi.h

# Only modify the new, private build stage. The pinned SDK has both
# stdio ("sdmc:/switch/...") and fsFsCreateDirectory ("/switch/...") paths.
# Require the reviewed number of substitutions per file on every SDK bump.
(
    cd netbird-switch
    # Keep the SDK's fd mapping and shutdown behavior. A timed media read
    # must return to common-c after one BSD timeout.
    sed 's/\r$//' "$remote_dir/timed-udp.patch" | git apply -
    perl -0777 -pi -e '
        my %expected = (
            "source/netbird_login.c" => 3, "source/netbird_api.c" => 2,
            "source/debug_log.c" => 2, "source/wg_config.c" => 1,
            "include/wg_config.h" => 2,
        );
        my $count = s{"(sdmc:)?/switch/netbird(?=[/"])}{"$1/switch/AriaNX/netbird}g;
        die "Check SDK storage paths in $ARGV\n" unless $count == $expected{$ARGV};
    ' source/{netbird_login,netbird_api,debug_log,wg_config}.c include/wg_config.h
)

build_wg() (
    cd "$1"
    local flags=("${remote_flags[@]}" -Iinclude -Ilibrary/crypto -Isrc -Ilibrary/lwip/src/include
                 -Ilwip-relay/include -Ilwip-relay/include/arch)
    local core=(init def inet_chksum ip mem memp netif pbuf raw stats sys timeouts tcp tcp_in tcp_out udp dns icmp ip4 ip4_addr ip4_frag)
    local transport=(src/*.c library/crypto/*.c)
    local objects=() module
    for module in "${transport[@]}"; do module=${module##*/}; objects+=("${module%.c}.o"); done
    "$arm-gcc" "${flags[@]}" -std=gnu11 -c "${transport[@]}" lwip-relay/src/{sys_arch,wg_netif}.c
    "$arm-gcc" "${flags[@]}" -std=gnu11 -include "$remote_dir/worker-output.h" -c \
        library/lwip/src/core/{init,def,inet_chksum,ip,mem,memp,netif,pbuf,raw,stats,sys,timeouts,tcp,tcp_in,tcp_out,udp,dns}.c \
        library/lwip/src/core/ipv4/{icmp,ip4,ip4_addr,ip4_frag}.c
    for module in "${core[@]}"; do
        cp "$module.o" "lwip_$module.o"
        objects+=("lwip_$module.o")
    done
    "$arm-ar" rcs libwireguard.a "${objects[@]}" sys_arch.o wg_netif.o
)
build_wg standalone
build_wg netbird-switch/library/wg-nx
(
    cd netbird-switch
    modules=(netbird_api wg_config netbird_login nacl_box tweetnacl nb_protocol h2client debug_log signal_client relay_client)
    wg=library/wg-nx
    cp "$wg/libwireguard.a" libnetbird.a
    flags=(-Iinclude "-I$wg/include" "-I$wg/src" "-I$wg/lwip-relay/include" "-I$wg/library/crypto" "-I$wg/library/lwip/src/include")
    # Compile login separately while preserving the pinned SDK archive order.
    sources=()
    for module in "${modules[@]}"; do
        if [[ $module != netbird_login ]]; then sources+=("source/$module.c"); fi
    done
    "$arm-gcc" "${remote_flags[@]}" "${flags[@]}" -std=gnu11 -c "${sources[@]}"
    "$arm-gcc" "${remote_flags[@]}" "${flags[@]}" -std=gnu11 -include "$remote_dir/worker-output.h" \
        -c source/netbird_login.c
    if [[ -n "${ARTEMIS_ARM_BIN:-}" ]]; then flags+=(-include "$remote_dir/bsd-tls.h"); fi
    "$arm-gcc" "${remote_flags[@]}" "${flags[@]}" -std=gnu11 -c socket_fixed.c
    "$arm-gcc" "${remote_flags[@]}" "${flags[@]}" -std=gnu11 "-I$repo/app/src/vpn" \
        -include ../abi.h -c source/netbird_core.c
    "$arm-gcc" "${remote_flags[@]}" -std=gnu11 -c handle_full.c
    "$arm-ar" rcs libnetbird.a netbird_core.o "${modules[@]/%/.o}" socket_fixed.o
    cmake -DCMAKE_POLICY_DEFAULT_CMP0007=NEW -DNETBIRD_ARCHIVE="$PWD/libnetbird.a" -DNETBIRD_AR="$arm-ar" -DNETBIRD_NM="$arm-nm" \
        -DNETBIRD_OBJCOPY="$arm-objcopy" -P "$repo/cmake/NetBirdNamespace.cmake"
    cp libnetbird.a handle_full.o ..
)
cp standalone/libwireguard.a .
sed 's/extern "C" bool netbird_is_ready(void);/#include <netbird.h>/' "$repo/app/src/utils/NetBirdFastUdp.cpp" > FastUdp.cpp
cxx=("$arm-g++" "${remote_cxx[@]}" "${remote_flags[@]}" -DENABLE_NETBIRD -Inetbird-switch/include
     "-I$repo/app/src/vpn" -Istandalone/include -Istandalone/lwip-relay/include -Istandalone/library/lwip/src/include)
rename=()
while IFS= read -r symbol; do rename+=("-D$symbol=impl_$symbol"); done < <(
    sed -nE 's/^extern .* (wg_nx_[a-z0-9_]+)\(.*/\1/p' abi.h
)
[[ ${#rename[@]} -eq 10 ]] || { echo "Review WireGuard exception guards" >&2; exit 1; }
"${cxx[@]}" "${rename[@]}" -c "$repo/app/src/vpn/wg_nx_real.cpp"
"${cxx[@]}" -c "$remote_dir/guard.cpp" "$repo/app/src/vpn/WireGuardConfig.cpp" \
    standalone/lwip-relay/src/wg_lwip_relay.cpp FastUdp.cpp
"$arm-ar" rcs libwireguard.a guard.o wg_nx_real.o WireGuardConfig.o wg_lwip_relay.o
"$arm-ar" rcs libnetbird.a FastUdp.o
touch ready
cd "$remote_cache"
mv -T "$tmp" "$remote_stage"
