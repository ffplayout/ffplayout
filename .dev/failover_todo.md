# Failover across ffplayout instances

Support planned handover between two ffplayout instances and quorum-based
automatic failover when the active instance or its program output fails.

## Two instances with planned handover

- [ ] Allow an explicit handover request while the peer is reachable. An
  optional host or guest shutdown hook can make the same request before
  poweroff or reboot, while ffplayout and networking are still available.
  The standby confirms it is ready. The active instance stops publishing and
  persists its standby role before sending the release. The peer persists the
  release, starts publishing, and acknowledges the handover. Retrying the same
  release must be safe, and the previous active instance starts in standby
  after a reboot.
- [ ] Keep ffplayout package updates, `systemctl reload`, and `systemctl restart`
  free of handover signals. Treat `SIGTERM`, `ExecStop`, and `ExecStopPost` as
  service lifecycle events. Preserve the active role across a routine restart
  unless an explicit handover or manual takeover has changed it. Test that
  updates and service reloads or restarts never send a release to the standby.
- [ ] On heartbeat loss without a release, alert the operator and offer manual
  takeover after confirming that the previous instance has stopped publishing.
  For HLS, report whether a media playlist at the origin still advances as an
  additional health signal. A stalled playlist alone does not grant publishing
  rights.

## Automatic failover with quorum

- [ ] Consider three or more voting ffplayout instances in independent failure
  domains. With three voters, a majority of two can authorize takeover after
  one instance fails. Enforce exclusive publishing so a previous leader that
  loses its authority cannot continue publishing or resume after recovery.

## Shared requirements

- [ ] Define how instances share or replicate channel configuration, schedules,
  and playout state so a standby can resume at the intended program position.
- [ ] Detect unhealthy playout or stale output and select a healthy standby.
  Ensure only one instance publishes to a shared destination, including during
  network partitions and when the previous instance returns.
- [ ] Define failback behavior and expose the active instance and takeover reason.
- [ ] Test process and host failure, loss of output, a network partition, and
  recovery. Measure the interruption at the playback endpoint.
