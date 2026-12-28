export const rustRuns = [{
  job: 'core/storage-local',
  command: 'cargo test -p canaveral-volume --locked',
  targets: ['canaveral_volume', 'local_volume_processes'],
  platformJob: true,
}, {
  job: 'core/storage-native',
  command: 'bash tools/ci/volume-fixture.sh',
  inventoryCommand: 'cargo test -p canaveral-volume --test snapshot_native --locked',
  targets: ['snapshot_native'],
  platformJob: true,
  explicitIgnored: [
    'a_busy_ext4_volume_is_copied_with_a_pause',
    'the_kernel_names_every_write_to_the_disk_of_a_volume',
    'a_snapshot_of_a_very_busy_volume_holds_what_the_disk_held_at_the_pause',
    'a_busy_volume_is_cloned_where_the_filesystem_can',
    'a_disk_that_fills_during_the_copy_leaves_no_snapshot_and_a_working_volume',
    'data_written_during_the_copy_does_not_use_room_promised_to_a_volume',
    'a_volume_stays_in_the_page_cache_where_its_disk_needs_that',
  ],
}];

export function derive(add, rustMembers) {
  const local = 'src/core/storage/volumes/src/local.rs';
  for (const [kind, type] of [
    ['volume-state', 'VolumeState'],
    ['volume-outcome', 'Outcome'],
    ['volume-refusal', 'Refusal'],
    ['volume-error', 'Error'],
    ['volume-exposure', 'Exposure'],
    ['volume-confinement', 'Confinement'],
  ]) {
    add(kind, rustMembers(local, `pub enum ${type}\\b`, /^    ([A-Z]\w*)[ {(,]/gm));
  }
  add('volume-limit', rustMembers(local, 'pub struct Limits\\b', /^    pub (\w+):/gm));
  add('volume-floor', rustMembers(local, 'impl Floors\\b', /^    pub (?:const )?fn (\w+)\b/gm));
  const snapshot = 'src/core/storage/volumes/src/local/snapshot.rs';
  const transfer = 'src/core/storage/volumes/src/transfer.rs';
  for (const file of [local, snapshot, transfer]) {
    add('volume-operation', rustMembers(file, 'impl LocalVolumes\\b', /^    pub fn (\w+)\b/gm));
  }
  add('volume-pass', rustMembers(transfer, 'pub enum Pass\\b', /^    ([A-Z]\w*)[ {(,]/gm));
  add('snapshot-error', rustMembers(snapshot, 'pub enum SnapshotError\\b', /^    ([A-Z]\w*)[ {(,]/gm));
  const sealed = 'src/core/storage/volumes/src/local/snapshot/sealed.rs';
  for (const file of [snapshot, sealed]) {
    add('snapshot-operation', rustMembers(file, 'impl Snapshots\\b', /^    pub fn (\w+)\b/gm));
  }
  add('volume-attachment', rustMembers(local, 'impl Attachment\\b', /^    pub fn (\w+)\b/gm));
}
