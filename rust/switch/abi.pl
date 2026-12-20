#!/usr/bin/env perl
# Generate both sides of the cross-compiler check from the same field list.
# The target is little-endian. Never execute an ARM binary on the build host.
use strict;
use warnings;
my (@c, @rust);
sub pair {
    push @c, $_[0];
    push @rust, $_[1];
}
sub layout {
    my ($c, @fields) = @_;
    (my $r = $c) =~ s/^struct //;
    pair("sizeof($c)", "size_of::<libc::$r>()");
    pair("_Alignof($c)", "align_of::<libc::$r>()");
    for my $f (@fields) {
        pair("offsetof($c, $f)", "offset_of!(libc::$r, $f)");
    }
}

layout($_) for qw(off_t time_t mode_t ino_t dev_t uid_t gid_t nlink_t clockid_t
    blksize_t blkcnt_t suseconds_t socklen_t sa_family_t in_port_t
    pthread_t pthread_key_t pthread_attr_t pthread_mutex_t pthread_mutexattr_t
    pthread_cond_t pthread_condattr_t pthread_rwlock_t);
layout('struct stat', qw(st_dev st_ino st_mode st_nlink st_uid st_gid
    st_rdev st_size st_atim st_mtim st_ctim st_blksize st_blocks));
layout('struct dirent', qw(d_ino d_type d_name));
layout('struct timespec', qw(tv_sec tv_nsec));
layout('struct timeval', qw(tv_sec tv_usec));
layout('struct pollfd', qw(fd events revents));
layout('struct ip_mreq', qw(imr_multiaddr imr_interface));
layout('struct addrinfo', qw(ai_flags ai_family ai_socktype ai_protocol
    ai_addrlen ai_addr ai_canonname ai_next));
layout('struct sockaddr', qw(sa_len sa_family sa_data));
layout('struct sockaddr_storage', qw(ss_len ss_family));
layout('struct sockaddr_in', qw(sin_len sin_family sin_port sin_addr));
layout('struct sockaddr_in6', qw(sin6_family sin6_port sin6_flowinfo sin6_addr sin6_scope_id));
pair($_, "libc::$_") for qw(
    O_RDONLY O_WRONLY O_RDWR O_CREAT O_EXCL O_TRUNC O_APPEND O_NONBLOCK
    S_IFMT S_IFREG S_IFDIR SEEK_SET SEEK_CUR SEEK_END CLOCK_REALTIME CLOCK_MONOTONIC
    AF_INET AF_INET6 SOCK_STREAM SOCK_DGRAM IPPROTO_TCP IPPROTO_UDP TCP_NODELAY
    SOL_SOCKET SO_BROADCAST SO_ERROR SO_RCVTIMEO SO_SNDTIMEO SO_REUSEADDR
    FIONBIO MSG_PEEK POLLIN POLLOUT POLLERR POLLHUP POLLNVAL
    IPPROTO_IP IP_MULTICAST_IF IP_MULTICAST_TTL IP_MULTICAST_LOOP
    IP_ADD_MEMBERSHIP IP_DROP_MEMBERSHIP IP_TTL F_GETFL F_SETFL
    ENOENT EEXIST ENOTDIR EACCES EINVAL EINTR EAGAIN EWOULDBLOCK
    EPIPE EINPROGRESS ETIMEDOUT ECONNRESET ECONNREFUSED ENETUNREACH
);

if (!@ARGV) {
    print "#include <$_>\n" for qw(stddef.h stdint.h sys/stat.h dirent.h
        fcntl.h unistd.h time.h sys/time.h pthread.h netdb.h netinet/in.h netinet/tcp.h
        sys/socket.h sys/ioctl.h poll.h errno.h);
    print "__attribute__((section(\".artemis_abi\"))) const uint32_t abi[] = {\n";
    print "    (uint32_t)($_),\n" for @c;
    print "};\n";
} else {
    open my $file, '<:raw', $ARGV[0] or die "$ARGV[0]: $!";
    my @values = unpack('V*', do { local $/; <$file> });
    die "Unexpected SDK ABI table size\n" unless @values == @rust;
    print "#![no_std]\nuse core::mem::{size_of, align_of, offset_of};\n";
    for my $i (0..$#values) {
        print "const _: () = assert!(($rust[$i] as u32) == $values[$i], \"SDK mismatch: $c[$i]\");\n";
    }
    print STDERR "Checking ", scalar(@rust), " Switch SDK ABI values\n";
}
