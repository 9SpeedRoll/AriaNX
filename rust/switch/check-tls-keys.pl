use strict;
use warnings;

# libnx 4.12 has 12 process-wide thread-local keys. C++ exception handling
# reserves one. Leave another spare even if every lazy Rust key is used.
# Count distinct data addresses from nm, including the three keys that the
# pinned Rust std library manages directly outside thread_local! storage.
my %keys;
my %runtime;
my $storage = 0;
while (<>) {
    next unless /^([0-9a-fA-F]+) [bBdD] (_R\S+)/;
    my ($address, $symbol) = ($1, $2);
    if ($symbol =~ /___RUST_STD_INTERNAL_VAL(?:\.|$)/) {
        $storage++;
    } elsif ($symbol =~ /(key_based7CLEANUP|6thread7current7CURRENT|6thread7current2id2ID)(?:\.|$)/) {
        $runtime{$1} = 1;
    } else {
        next;
    }
    $keys{$address} = $symbol;
}
die "Unrecognized Rust TLS symbols; recheck the Switch toolchain\n"
    unless $storage && keys(%runtime) == 3;
my $count = scalar keys %keys;
print "Switch Rust thread-local keys: $count (budget 10)\n";
if ($count > 10) {
    print STDERR "$keys{$_}\n" for sort keys %keys;
    die "Switch thread-local key budget exceeded\n";
}
