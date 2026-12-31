export const rustRuns = [
  {
    job: 'core/linux-https-wire',
    command:
      'cargo test -p canaverald --features lab-acme-authority --locked --test https_linux_wire -- --ignored --nocapture --test-threads=1',
    inventoryCommand:
      'cargo test -p canaverald --features lab-acme-authority --locked --test https_linux_wire',
    targets: ['https_linux_wire'],
    explicitIgnored: [
      'a_public_app_keeps_answering_when_a_host_loses_power',
      'a_verified_hostname_serves_https_from_claim_to_withdrawal',
    ],
    platformJob: true,
  },
];
