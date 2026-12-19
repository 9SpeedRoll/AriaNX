use strict;
use warnings;

# Translate the narrow Rust import surface into declarations checked by gcc
# against both SDK headers and the patched NetBird implementation. Fail on
# new syntax rather than silently dropping imports from the link test.
my %types = (
    'Handle' => 'WgNxTunnel *', '*const c_char' => 'const char *',
    '*mut c_char' => 'char *', 'u16' => 'uint16_t', 'bool' => 'bool',
    'usize' => 'size_t', 'c_int' => 'int',
);
sub ctype {
    my $name = shift;
    return $types{$name} // die "Unrecognized ABI type: $name\n";
}
local $/;
my $src = <>;
$src =~ /type\s+Handle\s*=\s*\*mut c_void;/ or die "Check opaque handle ABI\n";
print "#include <netbird.h>\n#include <wg_nx.h>\n";
my %seen;
while ($src =~ /extern "C"\s*\{([^{}]*)\}/g) {
    my $block = $1;
    while ($block =~ s/^\s*fn\s+(\w+)\s*\(([^()]*)\)\s*(?:->\s*([^;]+))?;//) {
        my ($name, $args, $result) = ($1, $2, $3);
        die "Repeated import $name\n" if $seen{$name}++;
        my @params;
        for (split /,/, $args) {
            next if /^\s*$/;
            s/^\s*\w+:\s*// or die "Bad parameter: $_\n";
            s/\s+$//;
            push @params, ctype($_);
        }
        my $ret = defined $result ? ctype($result) : 'void';
        my $params = @params ? join(', ', @params) : 'void';
        print "extern $ret $name($params);\n";
    }
    die "Unknown import syntax: $block\n" if $block =~ /\S/;
}
die "Review changes to the remote SDK imports\n" unless keys(%seen) == 25;
