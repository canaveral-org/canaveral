export const rustRuns = [{
  job: 'core/linux-https-wire',
  command: 'cargo test -p canaverald --features lab-acme-authority --locked --test https_linux_wire -- --ignored --nocapture',
  inventoryCommand: 'cargo test -p canaverald --features lab-acme-authority --locked --test https_linux_wire',
  targets: ['https_linux_wire'],
  explicitIgnored: ['a_verified_hostname_serves_https_from_claim_to_withdrawal'],
  platformJob: true,
}];
