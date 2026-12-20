use strict;
use warnings;

# Moonlight calls the mapper synchronously from performRtspHandshake.
# Reject a missing listener before audio notification, SETUP or PLAY.
# Check the complete call sites so a changed common-c patch fails staging.
local $/;
my $source = <>;
my %channels = (Audio => 48000, Video => 47998, Control => 47999);
for my $name (sort keys %channels) {
    my $port = $name . "PortNumber";
    my $negotiated = lc($name) . "Negotiated";
    my $call = "$port = artemis_proxy_udp_port(serverInfo->address, $channels{$name},";
    my $args = "$negotiated ? $port : 0);";
    my $count = $source =~ s/(\Q$call\E\s+\Q$args\E)/$1
        if ($port == 0) {
            freeMessage(&response);
            ret = -1;
            goto Exit;
        }/g;
    die "Review $name UDP port callback\n" unless $count == 1;
}
print $source;
