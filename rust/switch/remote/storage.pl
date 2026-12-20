# Check the SDK archives before section GC and both linked AArch64 ELFs.
# Rust can concatenate non-NUL-terminated literals, e.g. read-only migration
# paths. Restrict the archive check to SDK storage, and the ELF check to VPNs.
use strict;
use warnings;

@ARGV or die "Expected remote SDK archives or a linked ELF\n";
my $login = 0;
for my $path (@ARGV) {
    open my $f, '<:raw', $path or die "$path: $!\n";
    local $/;
    my $bytes = <$f>;
    length($bytes) or die "Empty file: $path\n";
    if ($path !~ /\.elf$/) {
        die "Foreign storage path in $path\n"
            if $bytes =~ m{sdmc:/(?!switch/AriaNX-Rust/netbird(?:/|\0))|(?:^|\0)/switch/(?!AriaNX-Rust/netbird(?:/|\0))}i;
    }
    die "Shared VPN storage path in $path\n"
        if $bytes =~ m{/switch/netbird|sdmc:/switch/(?:tailscale|wireguard|wg-nx)}i;
    $login ||= index($bytes, "sdmc:/switch/AriaNX-Rust/netbird/key.bin\0") >= 0;
}
die "Missing isolated NetBird login path\n" unless $login;
