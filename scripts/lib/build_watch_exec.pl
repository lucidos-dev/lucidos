#!/usr/bin/perl
# build_watch_exec.pl: become the checkout's one build-watch (ADR 0438).
#
# Usage: perl build_watch_exec.pl <app-dir> <watch-lock> <pidfile> <start-fd>
#        <command> [args...]
#
# start_frontend_built runs this while it holds .build-watch/start.lock on
# <start-fd>, and this process inherits that descriptor. In order, it:
#
#   1. takes <watch-lock> exclusively, waiting out a dying watcher until the
#      deadline in LUCIDOS_BUILD_WATCH_WAIT_SECS (default 180), then exits 75,
#      so no wrapper holds start.lock forever behind an outside holder;
#   2. when LUCIDOS_BUILD_WATCH_RESTART_ID names a restart, records itself as
#      that restart's watcher, but only while the request is still pending
#      (build_watch_restart.pl). A request that settled or timed out meanwhile
#      makes it exit 0 having started nothing;
#   3. removes the previous exit record and dist.staging under the owner lock.
#      dist/ and dist.prev stay, so the last good build is served until this
#      watcher publishes;
#   4. writes its start token to <pidfile>.start, then publishes its pid to
#      <pidfile>, both by rename (build_watch_identity.sh reads the pair);
#   5. closes its copy of start.lock, so the next launcher sees the watch held;
#   6. execs <command> with watch.lock still open, so the watcher holds it for
#      its whole life and the kernel drops it when the watcher dies.
use strict;
use warnings;
use Errno qw(ENOENT);
use File::Basename qw(dirname);
use Fcntl qw(:flock F_GETFD F_SETFD FD_CLOEXEC);
use File::Path qw(remove_tree);
use POSIX ();
use Time::HiRes qw(sleep time);

my ($app, $lock, $pidfile, $start_fd, @cmd) = @ARGV;
die "usage: build_watch_exec.pl <app-dir> <watch-lock> <pidfile> <start-fd> <command> [args...]\n"
    unless defined $start_fd && @cmd;

my $session = POSIX::setsid();
warn "build-watch: setsid: $!\n" if !defined($session) || $session < 0;

my $wait_secs = $ENV{LUCIDOS_BUILD_WATCH_WAIT_SECS} // 180;
die "build-watch: LUCIDOS_BUILD_WATCH_WAIT_SECS must be a number of seconds\n"
    unless $wait_secs =~ /^\d+$/;
my $deadline = time() + $wait_secs;
open(my $watch, '>>', $lock) or die "build-watch: open $lock: $!\n";
until (flock($watch, LOCK_EX | LOCK_NB)) {
    die "build-watch: lock $lock: $!\n" unless $!{EWOULDBLOCK};
    if (time() >= $deadline) {
        warn "build-watch: $lock is still held after ${wait_secs}s, so this wrapper gives up\n";
        exit 75;
    }
    sleep 0.2;
}

sub publish {
    my ($path, $text) = @_;
    my $tmp = "$path.$$.tmp";
    open(my $out, '>', $tmp) or die "build-watch: write $tmp: $!\n";
    print {$out} $text;
    close $out or die "build-watch: write $tmp: $!\n";
    rename($tmp, $path) or die "build-watch: publish $path: $!\n";
}

my $identity = dirname(__FILE__) . '/build_watch_identity.sh';
my $token = `bash "$identity" token $$`;
die "build-watch: cannot read this process's start token\n" if $? != 0 || $token eq '';
chomp $token;

my $bw_dir = dirname($lock);
my $restart_id = $ENV{LUCIDOS_BUILD_WATCH_RESTART_ID} // '';
if ($restart_id ne '') {
    require(dirname(__FILE__) . '/build_watch_restart.pl');
    unless (BuildWatchRestart::claim_watcher($bw_dir, $restart_id, $$, $token)) {
        warn "build-watch: restart $restart_id is no longer pending, so this wrapper starts nothing\n";
        exit 0;
    }
    delete $ENV{LUCIDOS_BUILD_WATCH_RESTART_ID};
}

my $exit_record = "$bw_dir/exit.json";
unlink($exit_record) or $! == ENOENT or die "build-watch: remove $exit_record: $!\n";
# INVARIANT: In a source store the holder of frontend.lock owns this folder.
remove_tree("$app/dist.staging") unless -e "$app/../../../trusted.json";

publish("$pidfile.start", "$token\n");
publish($pidfile, $$);

POSIX::close($start_fd);

# Perl opens files close-on-exec. The watcher must keep this one.
my $flags = fcntl($watch, F_GETFD, 0) or die "build-watch: fcntl: $!\n";
fcntl($watch, F_SETFD, $flags & ~FD_CLOEXEC) or die "build-watch: fcntl: $!\n";

exec { $cmd[0] } @cmd or die "build-watch: exec $cmd[0]: $!\n";
