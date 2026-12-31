// The keys match model::route::Route. Actions belong to the content and
// heading of a route. Shell navigation is listed separately.
export const shellActions = [
  'Home', 'Projects', 'Cluster', 'Storage', 'Apps', 'Account', 'Find or do', 'Back', 'Forward',
  'Canaveral Console', 'Minimize', 'Maximize', 'Restore', 'Close', 'Open menu',
  /^Cluster connection, /, /^Account, /, /, project menu$/, 'Project canvas',
];

export const serviceTabs = ['Deployments', 'Variables', 'Metrics', 'Logs', 'Settings'];

export const screenControls = {
  rename: /^Rename$/,
  edit: name => ['Edit', `Edit ${name}`],
  installationName: /^Installation name$/,
  save: /^Save$/,
  stale: /^Someone changed this while you were editing it/,
  openOrganisation: /^Open organisation Trial Workshop\b/,
  projectSettings: /^Settings$/,
  newProject: /^New project$/,
  create: /^Create$/,
  openProject: name => `Open project ${name}`,
  deleteProject: /^Delete$/,
  confirmProjectDeletion: /^Delete project$/,
  projectNotEmpty: /project is not empty/i,
  newService: /^New service$/,
  vm: /^Open virtual machine trial-vm\b/,
  request: /^Open request .*trial\/sandbox\b/i,
  route: /^Open route trial-address\b/,
  noLease: /request has no lease/i,
  name: /^Name$/,
  changeName: /^Change name$/,
  invalidName: /(?:enter|give|needs?) (?:it )?a name|a name is needed|name (?:cannot|must|is too)/i,
  removeDatabase: /^Delete(?: trial-data)?$/,
  bindDatabase: /^Connect(?: trial-data)?$/,
  changeBinding: /^Change service(?: (?:of |for )?trial-data)?$/,
  unbindDatabase: /^Disconnect(?: trial-data)?$/,
  sameBinding: /(?:already connected|already uses that service)/i,
  databaseName: /^Type the name of the database\b/,
  deleteData: /^Delete database and data$/,
  wrongDatabaseName: /(?:name.*does not match|not the name of this database)/i,
  changeSetting: name => `Change: ${name}`,
  resetSetting: name => `Use our default: ${name}`,
  reset: /^Use our default$/,
  days: /^Days$/,
  invalidNumber: /not a whole number/i,
  empty: {
    Services: /project has no service\b/i,
    VirtualMachines: /project has no virtual machine\b/i,
    Queue: /project has no requests\b/i,
    Routes: /project has no route\b/i,
    Databases: /nothing is stored here yet/i,
  },
};

const TECHNICAL = /^(?:Technical details|Hide details)\b/;
// A machine on the map of the cluster says what it does and how large it is.
const MACHINE = /^[^.]+\. (?:Runs|Takes) .*\bCPUs?\b/;

export const screens = {
  Home: { title: 'Home', actions: ['New project', 'All projects', 'Go to projects', /^Open project /, /^Open (?:machine|service) /, /^Open the cluster\b/] },
  Connection: { title: 'Connection', actions: [
    'Sign in', 'Sign out', 'Set up an account', 'Set up account', 'Make a connection link', 'Copy link',
    'Add an address by hand', 'Save profile', 'Details', 'Hide details', 'Use', 'Try again', 'Continue', 'Open it',
    'Use the new address and sign in again', 'Remove from this computer', 'Create a cluster', 'Connect to a cluster',
    "Use this computer's cluster", 'Save and sign in', 'Go back', /^Use /, /^More /, /^Hide /,
  ] },
  Account: { title: 'Account', actions: [
    'Change name', 'Accept an invitation', 'Change connection', 'Change password', TECHNICAL, /^Trial (?:Workshop|Invitation), (?:Owner|Member)$/,
  ] },
  Appearance: { title: 'Appearance', actions: [
    'As the system', 'Light', 'Dark', 'Make a theme', 'Add from text', 'Copy shown theme', 'Dismiss',
    /^(?:Neutral Light|Neutral Dark|Neutral light|Neutral dark|Clay|Harbour|Moss)(?:, selected)?$/,
    /^(?:Copy|Change|Delete) “.+”$/,
  ] },
  Installation: { title: 'Installation', actions: ['Rename', 'Technical details', 'Hide details', 'Try again'] },
  Organisations: { title: 'Organisations', actions: ['New organisation', /^Open organisation /, 'Try again'] },
  Organisation: { title: 'Organisation', actions: [
    'Add a member', 'New project', 'Disable', 'Enable', 'Setup credentials issued', 'Role history', 'Try again',
    TECHNICAL, /^Open project /, /^Setup credential for /, /^(?:Change role|Change the role of|Remove|Replace setup credential)/,
  ] },
  Nodes: { title: 'Cluster', actions: [
    'Add a machine', 'Cluster settings', 'Overview', 'Zoom in', 'Zoom out', 'Fit all', 'Try again', MACHINE, /^(?:Open|Show) (?:machine|node) /,
    /^acceptance-\d\b/, /^(?:Placement|Installation|Settings)$/,
  ] },
  Node: { title: 'Machine', actions: [
    'Edit', 'Remove', 'Drain', 'Cordon', 'Uncordon', 'Resume', TECHNICAL, 'Try again',
    // The map stays beside the machine.
    'Add a machine', 'Cluster settings', MACHINE,
  ] },
  Placement: { title: 'Placement', actions: [
    'Explain', 'Try again', 'Permanent', 'Ephemeral', 'As if another machine had just failed',
    /^(?:What it is|Processor|How long it runs|Organisation|Project|Machine), /,
  ] },
  Settings: { title: 'Settings', actions: ['Edit', 'Save', 'Restore default', 'Try again', /^(?:Change|Use our default): /] },
  Projects: { title: 'Projects', actions: ['New project', 'All projects', /^Open project /, 'Try again'] },
  ProjectCanvas: { title: 'Project', actions: [
    'Add', 'New service', 'Canvas', 'List', /^(?:Canvas|List), shown now$/, 'Settings', 'Deploy', 'Details', 'Undo', 'Redo', 'Arrange', 'Search', 'Fit all', 'Zoom in', 'Zoom out',
    /^Apply \d+ changes?$/, /^(?:Open|Select) (?:service|database|volume|virtual machine|address) /i,
  ] },
  Project: { title: 'Project settings', actions: [
    'Rename', 'Delete', 'Grant access', 'New key', 'Change role', 'Remove', 'Revoke', 'Role history', 'Try again',
    TECHNICAL, /^Change: /, /^Change the role of .+ in this project$/, /^Remove the access of /,
  ] },
  Services: { title: 'Services', actions: ['New service', 'New from JSON', 'Try again', /^Open service /, /^Read .* again$/] },
  Service: { title: 'Service', actions: [
    ...serviceTabs, 'Stop', 'Start', 'Restart', 'Remove', 'Roll back', 'Change size', 'Change ports and health check',
    'Edit as JSON', 'Change', TECHNICAL, 'Turn on', 'Turn off', 'Show to members', 'Try again',
    'View logs', /^Copy [^ :]+:\d+$/,
  ] },
  NewService: { title: 'New service', actions: ['Look up', 'Create service', 'Cancel', 'Try again'] },
  VirtualMachines: { title: 'Virtual machines', actions: ['New virtual machine', 'New from JSON', 'Try again', /^Open virtual machine /] },
  Vm: { title: 'Virtual machine', actions: [
    'Start', 'Stop', 'Restart', 'Remove', 'Delete', 'Edit', 'Edit as JSON', 'Open screen', 'Try again',
    /^Edit .+$/, 'Change management',
  ] },
  Queue: { title: 'Queue', actions: ['Try again', TECHNICAL, /^Open request /] },
  Ephemeral: { title: 'Ephemeral request', actions: [
    'Cancel request', 'Renew lease', 'Release lease', 'Open screen', 'Close screen', 'Try again',
  ] },
  Routes: { title: 'Routes', actions: ['New route', 'New from JSON', 'Try again', /^Open route /] },
  RouteDetail: { title: 'Route', actions: [
    'Edit', 'Edit as JSON', 'Delete', 'Remove', 'Try again', 'Check again', /^Edit .+$/, 'Change management',
    'Claim hostname', 'Verify', 'Withdraw hostname', 'Publish', 'Withdraw publication',
  ] },
  Databases: { title: 'Databases', actions: [
    'New database', 'Read the databases, volumes and services again', 'Try again', /^Open (?:database|volume) /,
  ] },
  Database: { title: 'Database', actions: [
    'Read the databases, volumes and services again', 'Try again',
    /^(?:Connect|Change service|Disconnect|Start|Stop|Delete)(?: .+)?$/,
  ] },
  Dashboard: { title: 'Apps', actions: ['View as member', 'Try again', /^(?:Open|Favorite|Unfavorite|Report) /] },
};

export function unexpectedActions(nodes, route) {
  const known = [...shellActions, ...screens[route].actions];
  return nodes.filter(node => (node.name || node.focusable) &&
      /^(?:button|button with a menu|link|menu item|check box|radio button|toggle button)$/.test(node.role))
    .filter(node => !known.some(pattern => typeof pattern === 'string' ? node.name === pattern : pattern.test(node.name)));
}

export function routeVariants(source) {
  const declaration = /pub enum Route \{([\s\S]*?)\n\}/.exec(source)?.[1];
  if (!declaration) throw new Error('Canaveral Console Route declaration is missing');
  return [...declaration.matchAll(/^    (\w+)(?:\([^\n]*\))?,$/gm)].map(match => match[1]);
}
