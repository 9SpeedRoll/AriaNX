# Merge the locked package inventories before Cargo normalizes dependency
# edges, then verify exact version, registry and checksum for every package.
use strict;
use warnings;
my $mode = shift;
my %seen;
my %compatible;
sub entries {
    my ($path) = @_;
    open my $fh, '<', $path or die "$path: $!";
    local $/;
    my $text = <$fh>;
    $text =~ s/\r//g;
    my (undef, @entries) = split /\[\[package\]\]\n/, $text;
    die "Empty Cargo lock: $path" unless @entries;
    return @entries;
}
sub identity {
    my ($entry) = @_;
    my @fields = ($entry =~ /^((?:name|version|source|checksum) = "[^"]+")$/mg);
    die "Invalid package record" unless @fields >= 2;
    return join " ", @fields;
}
print "version = 4\n\n" if $mode eq 'seed';
for my $path (splice @ARGV, 0, 2) {
    for my $entry (entries($path)) {
        next if $seen{identity($entry)}++;
        # Prefer the app's version when the probe uses a different patch
        # release. Rustls in particular must share the staged ring override.
        my ($name, $series) = $entry =~ /^name = "([^"]+)"\nversion = "(0\.\d+|[1-9]\d*)\./;
        die "Unknown Cargo version" unless defined $series;
        next if $compatible{"$name $series"}++;
        print "[[package]]\n$entry\n" if $mode eq 'seed';
    }
}
if ($mode eq 'check') {
    for my $entry (entries(shift)) {
        my $id = identity($entry);
        die "Unpinned dependency: $id\n" unless $seen{$id};
    }
}
