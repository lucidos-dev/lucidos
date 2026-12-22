#!/usr/bin/perl
# build_watch_restart.pl: the restart record, .build-watch/restart.json.
#
# The engine writes a restart request there, and every engine on the checkout
# settles it (frontend_refresh.rs). The start script and the wrapper only ask
# whether a request is still pending, and record which watcher serves it.
#
# Every read-modify-write holds restart.lock, a short exclusive lock taken for
# one read and one atomic rename. Nothing waits on another lock while holding
# it, so it can never deadlock with start.lock or watch.lock.
#
# Run it, or `require` it from Perl:
#   build_watch_restart.pl pending       <build-watch-dir> <restart-id>
#   build_watch_restart.pl claim-watcher <build-watch-dir> <restart-id> <pid> <token>
#   build_watch_restart.pl record-reuse  <build-watch-dir> <restart-id> <pid>
# Each exits 0 when the request is pending (and the write happened), 1 when it
# is not, and 2 on an error.

package BuildWatchRestart;

use strict;
use warnings;
use Fcntl qw(:flock);
use JSON::PP ();
use Time::HiRes ();

sub now_ms { int(Time::HiRes::time() * 1000) }

# A request is pending while it is this one, holds no outcome and no timeout
# claim, and its deadline has not passed.
sub is_pending {
    my ($record, $restart_id, $now_ms) = @_;
    return 0 unless ref $record eq 'HASH';
    return 0 unless ($record->{restart_id} // '') eq $restart_id;
    return 0 if defined $record->{outcome} || defined $record->{timing_out};
    my $deadline = $record->{deadline_ms};
    return 0 unless defined $deadline && $now_ms < $deadline;
    return 1;
}

sub read_record {
    my ($path) = @_;
    open(my $in, '<', $path) or return undef;
    local $/;
    my $text = <$in>;
    return eval { JSON::PP::decode_json($text) };
}

sub write_record {
    my ($path, $record) = @_;
    my $tmp = "$path.$$.tmp";
    open(my $out, '>', $tmp) or die "build-watch: write $tmp: $!\n";
    print {$out} JSON::PP->new->canonical->encode($record), "\n";
    close $out or die "build-watch: write $tmp: $!\n";
    rename($tmp, $path) or die "build-watch: publish $path: $!\n";
}

# with_pending <dir> <restart-id> <update>: under restart.lock, run <update> on
# the record when the request is pending, and write the result. Returns
# whether it was pending.
sub with_pending {
    my ($dir, $restart_id, $update) = @_;
    open(my $lock, '>>', "$dir/restart.lock") or die "build-watch: open $dir/restart.lock: $!\n";
    flock($lock, LOCK_EX) or die "build-watch: lock $dir/restart.lock: $!\n";
    my $path = "$dir/restart.json";
    my $record = read_record($path);
    my $pending = is_pending($record, $restart_id, now_ms());
    if ($pending && $update) {
        $update->($record);
        write_record($path, $record);
    }
    close $lock;
    return $pending;
}

sub pending { my ($dir, $id) = @_; return with_pending($dir, $id, undef) }

sub claim_watcher {
    my ($dir, $id, $pid, $token) = @_;
    return with_pending($dir, $id, sub {
        $_[0]{watcher_pid} = $pid + 0;
        $_[0]{watcher_started_at} = $token;
    });
}

sub record_reuse {
    my ($dir, $id, $pid) = @_;
    return with_pending($dir, $id, sub { $_[0]{reused_pid} = $pid + 0 });
}

sub main {
    my ($cmd, @args) = @_;
    my %commands = (
        'pending' => [2, \&pending],
        'claim-watcher' => [4, \&claim_watcher],
        'record-reuse' => [3, \&record_reuse],
    );
    my $entry = defined $cmd ? $commands{$cmd} : undef;
    if (!$entry || @args != $entry->[0]) {
        print STDERR "usage: build_watch_restart.pl pending|claim-watcher|record-reuse <build-watch-dir> <restart-id> [...]\n";
        return 2;
    }
    my $ok = eval { $entry->[1]->(@args) };
    if ($@) { print STDERR $@; return 2 }
    return $ok ? 0 : 1;
}

exit(main(@ARGV)) unless caller;

1;
