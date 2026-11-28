// @ts-check
/** User guide (English). One entry per page, four fixed keys: purpose / tasks / states / faq. */
export const GUIDE_EN = [
    {
        page: 'home',
        name: 'Console',
        purpose: 'Shows the core connection status, live speeds and the subscription and node in use, and gathers the everyday switches such as the system proxy, running mode and TUN.',
        tasks: [
            {
                name: 'Turn on the system proxy',
                steps: [
                    'In the “Controls” area, turn on “System proxy control”.',
                    'Programs that follow the system proxy settings (such as browsers) then reach the network through this app\'s mixed port.',
                    'Turn the switch off when it is no longer needed, and the system proxy stops being used.',
                ],
            },
            {
                name: 'Change the running mode',
                steps: [
                    'Under “Running mode”, click “Rule”, “Global” or “Direct”; the change takes effect immediately.',
                    'Afterwards, check the node in use on the “Node” line of the “Status” area.',
                ],
            },
            {
                name: 'Turn on the TUN adapter',
                steps: [
                    'Turn on “TUN adapter” so that the app takes over the network traffic of every program on this computer.',
                    'The first time on Windows and macOS, “TUN needs a system component” appears; click “Install and turn on” and approve once as administrator (Windows) or enter your password once (macOS).',
                    'The first time on Linux, confirm the authorization when prompted and enter your password once.',
                    'After that, turning TUN on or off no longer asks for authorization.',
                ],
            },
            {
                name: 'Check the current exit IP',
                steps: [
                    'In the “Status” area, click the “IP info” icon at the right end of the “Node” line.',
                    'The card shows the exit IP, ASN, ISP, organization, location and time zone.',
                    'Click “Refresh” to fetch it again, “Copy IP” to copy the address, or turn on “Auto refresh”.',
                ],
            },
            {
                name: 'Change the proxy ports',
                steps: [
                    'On the “Port settings” line, click the port number shown on the right.',
                    'In “Port configuration”, change “Mixed port” or “SOCKS5 port”; enter 0 to disable a port.',
                    'Click “Confirm” to save; the two ports cannot both be disabled and cannot use the same number.',
                ],
            },
            {
                name: 'Let other devices on the LAN use the proxy',
                steps: [
                    'Turn on “Allow LAN”.',
                    'On the other device, set the HTTP or SOCKS5 proxy to this computer\'s LAN IP and the “Mixed port”.',
                ],
            },
            {
                name: 'Adjust everyday preferences',
                steps: [
                    'In the right column of the “Controls” area, turn on “Launch at Login”, “Hide on Close”, “Lightweight mode”, “Node name scroll”, “Unified delay” or “Hide timed-out nodes” as needed.',
                    'Under “Theme”, choose “Light”, “Dark” or “Pink”.',
                ],
            },
        ],
        states: [
            { term: 'The paw icon at the top of the sidebar', meaning: 'Pink and still: connected to the core; amber and breathing: connecting; grey with a red glow: the connection to the core is lost.' },
            { term: 'DOWN / UP', meaning: 'The current download and upload speeds.' },
            { term: 'Live traffic wave', meaning: 'The blue wave above the centre line is upload and the green wave below is download; the crests rise and fall with the speed, and the wave settles into a thin line when idle.' },
            { term: 'The “Subscription” line', meaning: 'The name of the subscription (or node group, or combined subscription) in use.' },
            { term: 'The “Control group” line', meaning: 'The group that the console and features such as failover and auto speed test act on; when that group delegates to another group, the full path is shown; hidden in “Direct” mode.' },
            { term: 'The “Node” line', meaning: 'The node the control group is actually using; in rule mode, traffic that the rules send to other groups (such as streaming or AI services) uses the nodes of those groups.' },
            { term: '“Rule”, “Global”, “Direct”', meaning: '“Rule” picks a group for each kind of traffic according to the routing rules; “Global” sends all traffic through the proxy; “Direct” uses no proxy at all.' },
            { term: '“Failover”', meaning: 'When on, if the current node keeps failing, the app switches to another node in the same group that passed its latency test; each switch is recorded under “Logs” → “App logs”.' },
            { term: '“Lightweight mode”', meaning: 'Closing the window frees the memory used by the interface; click the tray icon to bring it back. While the window is closed, failover, auto speed test and the system proxy guard are paused.' },
            { term: '“Unified delay” and “Hide timed-out nodes”', meaning: '“Unified delay” leaves out the handshake time so that latency results of different protocols can be compared directly; “Hide timed-out nodes” hides nodes whose latency test failed from the node lists.' },
        ],
        faq: [
            {
                q: 'Turning on TUN asks me to install a system component.',
                a: 'TUN needs a component that runs with system rights (the PAW service). Click “Install and turn on” and approve once; if you stop using TUN later, you can uninstall it under “Settings” → “System & Compatibility”. Linux uses a one-time TUN authorization instead of a system component.',
            },
            {
                q: 'After an upgrade, turning on TUN shows “The system component needs an update” or “The system component needs repair”.',
                a: 'The installed system component is older than this app or not usable right now. Click “Update and turn on” or “Repair and turn on” and approve once; you can also click “Repair” on the “System component (TUN)” line under “Settings” → “System & Compatibility”.',
            },
            {
                q: 'TUN is on, but websites still do not go through the proxy.',
                a: 'TUN only takes over this computer’s traffic; which node the traffic uses is decided by the subscription in use. Right after installation with no subscription added, or after adding one without clicking its card in “Subscriptions”, the built-in empty configuration is used and all traffic goes direct. Click the card of the subscription you want to use in “Subscriptions”.',
            },
            {
                q: 'The node on the console differs from the node some websites actually use.',
                a: 'In rule mode, the “Node” line only reflects the control group\'s choice; traffic that the rules send to other groups (such as streaming or AI services) uses those groups\' own nodes, which you can view and change on the “Proxies” page.',
            },
            {
                q: 'After turning on the system proxy there is no internet access, and the app log says no HTTP / mixed port is listening.',
                a: 'The mixed port may be taken by another program (for example another proxy client). Change the port in “Port settings”, or close the program using it, then try again.',
            },
            {
                q: 'Why does traffic still bypass the proxy after I pick a node?',
                a: 'Make sure the running mode is not “Direct”. “Direct” mode uses no proxy at all, and the “Proxies” page shows “In Direct Mode, no traffic is proxied.”; switch to “Rule” or “Global”.',
            },
        ],
    },
    {
        page: 'proxies',
        name: 'Proxies',
        purpose: 'Lists the nodes of the current subscription by group, lets you choose the node each group uses, and tests node latency.',
        tasks: [
            {
                name: 'Switch nodes',
                steps: [
                    'Click a group title to expand the group.',
                    'For a group with sub-groups, click the “Expand sub-groups” icon on the right of its title to show or hide them.',
                    'Click the node card you want to use; the highlighted card shows the switch is done.',
                    'In rule mode, choose the node in the group that handles that kind of traffic, for example “Proxy” or “Streaming” among the preset groups.',
                ],
            },
            {
                name: 'Test latency',
                steps: [
                    'Click the “Test this group” icon on the right of a group title to test every node in the group.',
                    'Click the “Ping” icon at the bottom right of a node card to test only that node.',
                    'The test timeout can be changed with “Latency test timeout” under “Settings” → “Proxy Behavior”.',
                ],
            },
            {
                name: 'Find and arrange nodes',
                steps: [
                    'Click the “Search nodes in this group” icon and filter by name in the box that appears; press Esc to close it.',
                    'Click the sort icon to cycle through “Default”, “By name” and “By latency”; “Smart” is added when “Node scoring” is on.',
                    'Click the “Hide timeout nodes in this group” icon to hide failed nodes in that group only.',
                    'Click the “Locate current node” icon to expand the group and scroll to the node in use.',
                ],
            },
            {
                name: 'Arrange and show or hide groups',
                steps: [
                    'Hold the drag handle at the top centre of a group card (tooltip “Drag to reorder groups”), drag it to the new position and release.',
                    'Click a group\'s “Pin to top” icon to keep it at the top of the list.',
                    'Click “Show / hide groups” in the toolbar and untick the groups you do not want to see; hiding only affects this page, and traffic still goes through the group.',
                    'Click “Restore subscription group order” in the toolbar to clear the manual order and pins.',
                ],
            },
            {
                name: 'Set the control group',
                steps: [
                    'On the group you want the console and automatic features to act on, click the “Set as control group” icon.',
                    'When the icon is highlighted and its tooltip reads “This is the control group”, the change is done.',
                ],
            },
            {
                name: 'Restore subscription defaults',
                steps: [
                    'Click “Restore subscription defaults” in the toolbar.',
                    'Check the groups to be reset in the confirmation window and click “Confirm”.',
                ],
            },
            {
                name: 'Edit the nodes a group uses',
                steps: [
                    'When a node group or combined subscription is in use, right-click a group title.',
                    'Choose “Edit group members...” to open the “Group Rules” page with that group selected.',
                ],
            },
            {
                name: 'Pick a node by score automatically',
                steps: [
                    'Turn on “Node scoring” under “Settings” → “Proxy Behavior”.',
                    'Back on this page, click “Select best node” in the toolbar to switch the control group to the highest-scoring node.',
                ],
            },
        ],
        states: [
            { term: 'Colour bar next to the latency', meaning: 'Green: under 200 ms; yellow: 200–499 ms; red: 500 ms or more. Untested nodes show grey text without a bar.' },
            { term: '“Timeout”', meaning: 'No response within the timeout: the node may be offline, blocked or too slow. Shown in red, and the node name turns red too.' },
            { term: '“Failed”', meaning: 'The node could not be reached; common causes are a failed certificate check on nodes with a disguised SNI, a rejected handshake or wrong node parameters. Shown in red, and the node name turns red too.' },
            { term: '“Error”', meaning: 'The test itself did not complete (the core or system component did not respond); it does not mean the node is unusable. Shown in grey.' },
            { term: '“Not ready”', meaning: 'The core does not have this node yet (the configuration is switching); try again shortly. Shown in grey.' },
            { term: 'Group type labels', meaning: '“Select”: pick a node manually; “Auto”: chosen by latency tests; “Fallback”: uses available nodes in order; “Balance”: spreads traffic over several nodes; “Relay”: a multi-hop chain; other types show their raw type name.' },
            { term: '“Now →” and the number in a group title', meaning: 'After “Now →” is the node or sub-group the group currently points to; the number in the title is how many nodes the group has.' },
            { term: 'Notes next to a group title', meaning: '“Fallback group”: traffic that matches no rule goes to this group; in global mode “Used in global mode” or “Not used in global mode” is shown; “Taken over by the proxy chain”: the group is produced by the proxy chain.' },
            { term: '“Not proxied”', meaning: 'In rule mode, the control group currently resolves to a direct connection (or cannot be resolved), so its traffic does not go through a proxy; hover for details.' },
            { term: 'Highlighted card and flag', meaning: 'The highlighted card is the node the group currently uses; the flag of the node in use may be replaced by the measured exit location, and hovering shows “Measured exit” with the IP.' },
        ],
        faq: [
            {
                q: 'A latency test shows “Timeout” or “Failed”.',
                a: '“Timeout”: first make sure the node is still valid; you can also raise “Latency test timeout” under “Settings” → “Proxy Behavior”. “Failed”: nodes with a disguised SNI often fail their certificate check; turn on “Skip TLS verification” under “Settings” → “Network” and test again. If it still fails, check the node parameters or contact your provider.',
            },
            {
                q: 'A latency test shows “Error” or “Not ready”.',
                a: 'Neither result means the node is unusable: the first means the test request itself did not finish, the second means the configuration is switching. Test again shortly.',
            },
            {
                q: 'Clicking a node does nothing, and the app log says the group is driven by the proxy chain.',
                a: 'While a proxy chain is running, the chain controls the related groups and they cannot be changed here. Click “Stop” on the “Proxy Chain” page first, then pick a node.',
            },
            {
                q: 'The right-click menu of a group title has no “Edit group members...”.',
                a: 'The option is only offered for groups whose nodes can be picked in a node group or combined subscription. Provider subscriptions use their own groups; “Proxy” and “Auto Select” always contain all nodes and do not offer it either.',
            },
            {
                q: 'I hid a group and cannot find it.',
                a: 'Click “Show / hide groups” in the toolbar and tick it again; the number on the button shows how many groups are hidden. The control group cannot be hidden, and at least one group always stays visible.',
            },
        ],
    },
    {
        page: 'subscriptions',
        name: 'Subscriptions',
        purpose: 'Add, update and switch subscriptions; node groups, combined subscriptions and the subscriptions created by IP Optimize are also listed here in sections, and clicking a card switches to it.',
        tasks: [
            {
                name: 'Add a subscription',
                steps: [
                    'Click the “Add” icon at the top right.',
                    'Paste the subscription link; a base64-encoded subscription address or a sub:// or clash:// import link also works, and the recognition result appears below the box.',
                    'Click “Confirm”; once downloaded, the new subscription appears in the “Subscription links” section.',
                ],
            },
            {
                name: 'Add from a QR code or a file',
                steps: [
                    'Click the “Scan a QR code (clipboard image or image file)” icon: an image on the clipboard is read first, otherwise choose an image file; a recognised subscription address opens “Add subscription” with the address filled in.',
                    'Click the “Import file” icon and choose a local configuration file; it appears in the “Subscription files” section.',
                ],
            },
            {
                name: 'Switch the subscription in use',
                steps: [
                    'Click the subscription card you want to use.',
                    'An accent bar on the left of the card shows that it is in use.',
                ],
            },
            {
                name: 'Update subscriptions',
                steps: [
                    'Click the “Update” icon at the top right of a card to update one subscription, or click “Update all” in the toolbar to update every subscription link.',
                    'If the direct download fails, right-click the card and choose “Update via proxy” to download through the current proxy.',
                ],
            },
            {
                name: 'Edit subscription settings',
                steps: [
                    'Right-click a subscription card and choose “Edit”.',
                    'In “Edit subscription”, change the name, “Subscription URL”, “User-Agent”, the “Auto update” interval and “Ignore certificate errors when downloading”. “User-Agent” defaults to “Auto”: when the provider does not accept the current client identifier, PAW tries the identifiers of common clients in turn and remembers the one that works for this subscription; you can also choose one or enter your own.',
                    'Click “Save”.',
                ],
            },
            {
                name: 'Use the other right-click actions',
                steps: [
                    'Depending on the subscription type, the right-click menu also offers “Edit content”, “Edit externally”, “Copy Link”, “QR code”, “Open provider site”, “Show in Folder” and “Delete”.',
                    'On a subscription link, subscription file or node group card, choose “Export nodes” and pick where to save: its nodes are saved as one Clash node file (.yaml, nodes only, including passwords and other connection settings) that you can share or import into another client; combined and IP-optimized subscriptions cannot be exported.',
                ],
            },
            {
                name: 'Arrange sections and cards',
                steps: [
                    'Click a section name to collapse or expand that section, or click “Collapse all” in the toolbar to collapse every section at once.',
                    'Hold a section name and drag it to reorder sections; drag cards within a section to reorder them (“Combined subscriptions” shares its order with the “Nodes” page, and “IP optimized” shares its order with the “IP Optimize” tab of the “Nodes” page).',
                ],
            },
        ],
        states: [
            { term: 'Sections', meaning: '“Subscription links”, “Subscription files”, “Node groups”, “Combined subscriptions” and “IP optimized”; the number next to the name is the card count, and empty sections are not shown.' },
            { term: 'Accent bar on the left of a card', meaning: 'The subscription in use.' },
            { term: 'Update time on subscription link cards', meaning: 'How long ago the subscription was updated; yellow after 3 days, red after 7 days.' },
            { term: 'Traffic usage', meaning: 'Used / total with a percentage: green below 70%, yellow from 70% to 90%, red above 90%; the thin line below shows the usage; an expiry date that has passed is shown in red.' },
            { term: 'Subscription file and node cards', meaning: 'Show the protocol mix and node count, with the import or creation date at the bottom right.' },
            { term: '“Unsupported protocol” and “N of M nodes usable”', meaning: 'When every node of a subscription uses a protocol the core does not support, the card shows “Unsupported protocol” (red) and the subscription cannot be switched to; when only some nodes do, it shows “N of M nodes usable”: those nodes are left out when the subscription is used and the rest work as usual. Hover to see the protocols.' },
            { term: 'Flashing border and spinning icon', meaning: 'The “Update” icon spins while updating; after a successful update the border briefly turns green, after a failure it flashes red for about 2 seconds.' },
            { term: '“Optimized” and “Source node lost”', meaning: 'Labels on cards in the “IP optimized” section: “Optimized” means the subscription was created by IP Optimize from the results measured at that time; the app never tests it again or changes it by itself, so if a node has problems, test again on the IP Optimize page and click “Update subscription”. “Source node lost” means the front node it was built on no longer exists, so click “Rebind”.' },
            { term: 'Second line of an IP-optimized card', meaning: 'The source of the front node and the data center of the entries, for example My subscription · Los Angeles; hover over the card to see the full name of the front node and when the subscription was created.' },
            { term: '“Recognized: …”', meaning: 'The recognition result in “Add subscription”, meaning the input can be used as a subscription address; if subscription content or node links are recognized instead, you are directed to import them on the “Nodes” page, “Node groups” tab.' },
        ],
        faq: [
            {
                q: 'After pasting, I see “This is subscription content or node links, not a subscription address”.',
                a: 'What you pasted is the content of a subscription (a node list), not its address. Ask your provider for the subscription address, or import these nodes with “Import” on the “Nodes” page, “Node groups” tab.',
            },
            {
                q: 'Adding shows “The subscription server certificate could not be verified”.',
                a: 'Click “Ignore and retry” only if you trust the server. The choice is stored with this subscription, and you can turn off “Ignore certificate errors when downloading” in “Edit subscription” later.',
            },
            {
                q: 'A subscription update fails.',
                a: 'If the direct download fails, “Update” automatically retries through the proxy; you can also choose “Update via proxy” from the right-click menu directly. The reason is recorded under “Logs” → “App logs”.',
            },
            {
                q: 'A new node group does not appear on this page.',
                a: 'Node groups and combined subscriptions appear here once they have their first usable node; empty groups are shown only on the “Nodes” page.',
            },
            {
                q: 'Cards of node groups and combined subscriptions have no delete button.',
                a: 'They are managed on the “Nodes” page; click the “Manage on the Nodes page” arrow at the top right of the card to go there.',
            },
            {
                q: 'Can a provider subscription use this app\'s group rules?',
                a: 'Provider subscriptions use their own rules. To use this app\'s group rules with its nodes, go to “Nodes” → “Combined”, click “New combined subscription”, choose the subscription as a source and select its nodes (“All” selects them all); after saving, edit it on the “Group Rules” page and switch to it on this page.',
            },
            {
                q: 'A subscription card shows “Unsupported protocol”.',
                a: 'The nodes of this subscription use a protocol the mihomo core does not support, so this app cannot use them. Ask the provider for a subscription in Clash / mihomo format.',
            },
        ],
    },
    {
        page: 'nodes',
        name: 'Nodes',
        purpose: 'Manage the nodes you import (node groups), pick nodes from several sources to build a new subscription (combined subscriptions), and manage the nodes of IP-optimized subscriptions (IP Optimize).',
        tasks: [
            {
                name: 'Import nodes',
                steps: [
                    'On the “Node groups” tab, click the “Import” icon in the toolbar, or the “Import into group” icon on a group title.',
                    'Paste share links (one per line, or a base64 subscription); a mihomo YAML or sing-box / Xray JSON snippet, a Surge configuration or Quantumult X node lines, or the text of an .ovpn file also works.',
                    'To import OpenVPN, WireGuard or Surge configuration files, use “Import config files” to choose them (several at once); for OpenVPN files that need an account, enter the username and password shared by the batch.',
                    'Click “Import”; the dialog lists each entry as imported, duplicate or rejected.',
                ],
            },
            {
                name: 'Manage groups and nodes',
                steps: [
                    'Click “New group” in the toolbar to create a group.',
                    'Use “Rename group” and “Delete group and its nodes” on a group title; the “Default” group offers “Clear this group”.',
                    'Node cards offer “Ping”, “Copy share link (includes password)”, “Show QR code (includes password)”, “Rename node”, “Move to group” and “Delete”.',
                    'Drag a group name to reorder groups, and drag a node card to reorder it or move it to another group.',
                ],
            },
            {
                name: 'Test and sort',
                steps: [
                    'Click “Test all” in the toolbar to test every node, or “Test group latency” on a group title.',
                    'Click the sort icon on a group title to cycle through “Default order”, “By name” and “By latency”; each group keeps its own choice.',
                ],
            },
            {
                name: 'Create a combined subscription',
                steps: [
                    'Switch to the “Combined” tab and click “New combined subscription”.',
                    'Enter a “Name”, choose a source on the left (“Subscription links”, “Subscription files”, “Node groups”) and tick nodes; the right column lists the selection as you go.',
                    'Click “Save”; once it has usable nodes, the combined subscription appears on “Subscriptions”, ready to switch to.',
                ],
            },
            {
                name: 'Maintain a combined subscription',
                steps: [
                    'Click “Edit combined subscription” on its title to change sources and nodes; “Delete” removes only this list, never a subscription or node.',
                    'On a node card inside it, click “Rename (display only)” to change the name in this combination only, or “Remove from this combined subscription (the source is not touched)” to take the node out.',
                    'When nodes have been removed, a “Removed (N)” button appears on the right of the title; click it, then “Restore” in the list to restore a node.',
                    'Drag a combined subscription name to reorder; the “Combined subscriptions” section in “Subscriptions” follows the same order. Click the name to collapse or expand it, or “Collapse all” in the toolbar to collapse them all.',
                ],
            },
            {
                name: 'Manage the nodes of IP-optimized subscriptions',
                steps: [
                    'Switch to the “IP Optimize” tab; each IP-optimized subscription is shown as a section with its nodes in number order, on the same cards as “Node groups”.',
                    'Click “Test latency” on a card to test only that node, “Test latency” on a section title to test all nodes of that subscription, or “Test all” in the toolbar to test them one subscription at a time. Tests use the test account and do not affect the connection in use.',
                    'Click “Delete node” to remove the node from the subscription and add its address to the excluded list; the other nodes keep their names. The last node of a subscription cannot be deleted.',
                    'Drag a section name to reorder; the order is shared with the “IP optimized” section in “Subscriptions”. Click the name to collapse or expand it, or “Collapse all” in the toolbar to collapse them all.',
                ],
            },
            {
                name: 'Set the nodes each group uses',
                steps: [
                    'Click the “Group members” icon on a group or combined subscription title.',
                    'The “Group Rules” page opens with this one selected, where you pick nodes for each group.',
                ],
            },
        ],
        states: [
            { term: 'Tabs', meaning: '“Node groups”, “Combined” and “IP Optimize”; the toolbar at the top right changes with the tab.' },
            { term: 'Group title', meaning: 'The number next to the name is the node count; the “Default” group holds nodes without a group, stays last, and cannot be renamed or deleted.' },
            { term: 'Latency and failure labels', meaning: 'The same as on the “Proxies” page: the color bar shows speed; “Timeout” and “Failed” are red, “Error” and “Not ready” are grey.' },
            { term: 'Protocol and transport labels', meaning: 'The second line of a node card shows the protocol and transport (such as TCP or UDP); hovering over the card shows “server:port”.' },
            { term: 'Warning icon next to a combined subscription title', meaning: 'Shown when a source has a problem; hover to see why: the source subscription was deleted, became invalid or could not be read, or “N no longer in the subscription” (ticked nodes are currently missing from the source, with their names listed). Hidden while all sources are fine.' },
            { term: 'IP-optimized node cards', meaning: 'The same as node group cards: the first line shows the flag, the node name (flag + WARP · number, the flag following the data center measured during optimization) and the latency; the second the protocol, the transport and the data center of the entry; hovering shows the address and port. Before testing, the latency is the one measured during optimization; after testing it is this run\'s result, and “Failed” means the node did not connect this time.' },
            { term: '“Unusable”', meaning: 'A node of the subscription failed the latest test. The subscription is not changed by itself; delete the node, or click “Update subscription” on the IP Optimize page to replace it with a new entry.' },
            { term: 'Grayed-out buttons', meaning: 'Optimized subscriptions without a task record can only be viewed, with no testing or deleting; while another test is running, test buttons are grayed out and the tooltip gives the reason.' },
            { term: '“Source node lost”', meaning: 'On the “IP Optimize” tab, the front node this subscription was built on no longer exists; rebind it on the IP Optimize page.' },
        ],
        faq: [
            {
                q: 'Some links are rejected on import.',
                a: 'The dialog explains each one, for example a protocol the core does not support, a malformed link or a parameter the core cannot express. Fix them as suggested and import again, or import them as a YAML snippet.',
            },
            {
                q: 'Importing says “This is a subscription link, not a node”.',
                a: 'Add subscription addresses with “Add” on the “Subscriptions” page.',
            },
            {
                q: 'A new group does not show up on “Subscriptions”.',
                a: 'A group appears on “Subscriptions” after its first node is imported.',
            },
            {
                q: 'Will a node deleted on the “IP Optimize” tab come back after optimizing again?',
                a: 'No. The deleted address is added to the task\'s excluded list and will not be picked again; to allow it again, click “Restore” next to N excluded on the “IP Optimize” page.',
            },
            {
                q: 'Why can some IP-optimized subscriptions not be tested or edited?',
                a: 'These actions rely on the IP Optimize task record. Optimized subscriptions left by older versions without one can only be viewed; to remove the whole subscription, delete it on the “Subscriptions” page.',
            },
            {
                q: 'Connections dropped briefly after deleting a node.',
                a: 'Deleting a node reloads the subscription in use; connections recover after about 1–2 seconds, and the other nodes\' names and the selection on the “Proxies” page stay the same.',
            },
            {
                q: 'The test button is grey.',
                a: 'Another latency test is running, for example on the “Proxies” page. Hover over the button for the reason; you can test again once it finishes.',
            },
        ],
    },
    {
        page: 'rules',
        name: 'Group Rules',
        purpose: 'Choose the nodes each group may use in a node group or combined subscription, and create sub-groups for common services (such as Netflix or OpenAI) with their own nodes; the routing rules are built in and neither need nor allow editing.',
        tasks: [
            {
                name: 'Choose what to edit',
                steps: [
                    'At the top of the page, click “Node groups” or “Combined”.',
                    'Choose one in the drop-down; the one currently in use is marked “in use”.',
                ],
            },
            {
                name: 'Give a service its own nodes',
                steps: [
                    'In the right column, click the “Add services” icon at the right of the row of the main group the service belongs to (for example “Streaming”).',
                    'In the “Add services · Streaming” dialog, click the services to add (such as Netflix); selected ones are outlined, and several can be chosen at once.',
                    'Click “Confirm”; the new sub-group appears under the main group and is selected.',
                    'Tick the nodes for this service in the left column, then click the “Save” icon at the top right.',
                ],
            },
            {
                name: 'Limit the nodes of a main group',
                steps: [
                    'Click the main group row (its right side shows “All nodes” or “N nodes selected”).',
                    'Tick nodes in the left column; ticking none means all nodes are used.',
                    'Click the “Save” icon.',
                ],
            },
            {
                name: 'Find and tick nodes in bulk',
                steps: [
                    'Click the magnifier to the right of the drop-down and type a name or server address to filter; press Esc to clear and close it.',
                    'Narrow the list with the country filter, then use “All”, “Invert” and “None” on the nodes shown.',
                ],
            },
            {
                name: 'Remove a sub-group or undo changes',
                steps: [
                    'Click a main group row to expand its sub-groups, then click “Remove sub-group” at the right of the sub-group row; or remove the service\'s outline in the “Add services” dialog.',
                    'Click the “Undo changes” icon and then “Discard” in the confirmation window to return to the last saved state.',
                ],
            },
            {
                name: 'Use a sub-group on the Proxies page',
                steps: [
                    'On “Subscriptions”, switch to this node group or combined subscription.',
                    'On the “Proxies” page, expand the sub-group and click the node to use.',
                ],
            },
        ],
        states: [
            { term: '“Built-in rules”', meaning: 'The routing rules are built in and updated with each release; hover over the info icon next to it for the explanation.' },
            { term: 'Status of a main group', meaning: '“All nodes”: no limit is set; “N nodes selected”: only the ticked nodes are used.' },
            { term: '“Add services” icon', meaning: 'Shown only on main group rows that have services (such as “AI Services” or “Streaming”); click it to open the “Add services” dialog without changing the group being edited.' },
            { term: 'Sub-group row', meaning: 'Shows “N nodes” or “No nodes selected”; a sub-group without nodes is not created, and its traffic follows its main group. The Chinese models below the divider in “AI Services” (DeepSeek, GLM, Kimi, MiniMax, Qwen, WorkBuddy) are the exception: without nodes they follow the default rules (their China sites connect directly).' },
            { term: '“… node selection” at the top', meaning: 'The group being edited and its status, for example “Game Platforms node selection · All nodes”; a sub-group without nodes shows “No nodes selected” and follows its main group.' },
            { term: 'Row background and outline', meaning: 'Main group rows have a darker background; sub-group rows are lighter and indented; the row being edited has an accent outline.' },
            { term: 'Expanding and collapsing', meaning: 'Only the main group being edited is expanded: it stays in place with its sub-groups, the groups after it move to the bottom of the list, and newly added sub-groups appear in the space between; the sub-groups of other main groups are collapsed. Click the row of the main group being edited again to collapse its sub-groups, and the groups after it move up; the order does not change.' },
            { term: 'Selected-node lists', meaning: 'The selected nodes under each group are collapsed by default and only the count is shown; click the row of the group being edited again to expand or collapse it, and click “Remove” next to a node to take it out of the group.' },
            { term: 'Tooltip of a node in the left column', meaning: 'For a combined subscription, shows which subscription or node group the node comes from, plus its original name if it was renamed to avoid a duplicate; for a node group, shows the server address, port and protocol.' },
            { term: 'Dot on the save icon', meaning: 'With unsaved changes, the save icon turns to the accent color with a pulsing dot at its top right, and the tooltip reads “Save (unsaved changes)”; without changes both buttons are greyed out.' },
            { term: '“N nodes unavailable”', meaning: 'Ticked nodes are missing from this one; they are kept on save and take effect again once the nodes return. After clicking “Remove unavailable nodes”, they are removed on save.' },
            { term: '“Name · N” in the “Add services” dialog', meaning: 'The service is already added with N nodes; removing its outline deletes that sub-group.' },
        ],
        faq: [
            {
                q: 'My provider subscription is not on the Group Rules page.',
                a: 'This page only edits node groups and combined subscriptions; provider subscriptions use their own rules and groups. To use this app\'s group rules with a provider subscription\'s nodes, create a combined subscription under “Nodes” → “Combined”, select that subscription\'s nodes, and edit it on this page.',
            },
            {
                q: 'Why can “Proxy” and “Auto Select” no longer have nodes picked?',
                a: 'These two groups always contain all nodes of this one and are no longer shown here; nodes picked for them earlier are no longer used and are cleared on the next save. To auto-select among only some nodes, create a combined subscription that contains just those nodes.',
            },
            {
                q: 'Where does Apple Music traffic go now?',
                a: 'Apple Music now belongs to “Streaming”: without an Apple Music sub-group it follows the “Streaming” group (it used to follow “Apple”). To give it its own nodes, add the Apple Music service under “Streaming”.',
            },
            {
                q: 'Which group does Antigravity use?',
                a: 'An Antigravity service has been added under “AI Services”. Without that sub-group, Antigravity traffic follows “AI Services” and no longer follows the Gemini sub-group. Antigravity signs in through the “Google” group, so choose nodes in the same region for both.',
            },
            {
                q: 'Can the Gemini sub-group still be used?',
                a: 'Yes. The Gemini sub-group and its rules are unchanged; only the Gemini check was removed from the “Unlock Check” page, so check whether it works by visiting it yourself.',
            },
            {
                q: 'My changes have no effect.',
                a: 'Changes are written only after you click “Save”, and only the one currently in use is reloaded immediately. A sub-group without nodes is not created, and its traffic follows its main group.',
            },
        ],
    },
    {
        page: 'connections',
        name: 'Connections',
        purpose: 'Shows every connection passing through the core in real time, including its destination, matched rule, exit node, speed and duration, and lets you close connections.',
        tasks: [
            {
                name: 'Find a connection',
                steps: [
                    'Click the magnifier at the top right and type in “Search connections...”.',
                    'You can filter by domain, IP, port, rule, chain or process name; the box stays open while it has text.',
                ],
            },
            {
                name: 'Sort',
                steps: [
                    'Click “Download speed”, “Upload speed”, “Download total”, “Upload total” or “Duration” to sort from largest to smallest.',
                    'Click the same button again to cancel and show the newest connections first.',
                ],
            },
            {
                name: 'View connection details',
                steps: [
                    'Click any row to open the details panel.',
                    'The panel shows the matched rule, the chain (group → node), download and upload speeds and totals, and “Destination”, “Process”, “Type”, “Source”, “Network” and “Duration”.',
                ],
            },
            {
                name: 'Close connections',
                steps: [
                    'Click the “Close connection” icon at the right of a row, or “Close connection” in the details panel, to close just that connection.',
                    'Click “Close all” at the top right to close every connection at once, without a further confirmation.',
                ],
            },
            {
                name: 'Refresh',
                steps: [
                    'The page refreshes itself every 2 seconds; click the “Refresh” icon to refresh immediately.',
                ],
            },
        ],
        states: [
            { term: '“Total”', meaning: 'The current number of connections, not counting closed ones.' },
            { term: '“↓ Total” and “↑ Total”', meaning: 'Total download and upload traffic since the core started; counting restarts from 0 when the core restarts.' },
            { term: '“Active”', meaning: 'The number of connections that transferred data in the last refresh (green dot).' },
            { term: 'Labels in a row', meaning: 'In order: network type (TCP / UDP), inbound type, process name, exit node and matched rule; hover over the rule label for the full rule.' },
            { term: 'Colour of the exit node label', meaning: 'Green for direct (DIRECT), red for blocked (REJECT), the accent color for other nodes.' },
            { term: 'Duration', meaning: 'Measured from the connection\'s actual start time; hours are shown after one hour and days after one day.' },
            { term: 'Sort buttons', meaning: 'The active sort button is colored and shows ▼; with no sort selected, the newest connections come first.' },
            { term: '“Disconnected”', meaning: 'The connection in the details panel has ended; the numbers stop at their last values and the “Close connection” button is removed.' },
            { term: 'Spinning refresh icon', meaning: 'Connection data is being fetched.' },
        ],
        faq: [
            {
                q: 'The download / upload totals are not what I expected.',
                a: 'The totals at the top come from the core and include all traffic before this page was opened; they start again from 0 when the core restarts.',
            },
            {
                q: 'The list suddenly becomes empty.',
                a: 'When the core cannot be reached, the list and the numbers at the top are cleared; they come back automatically once the core is available again.',
            },
            {
                q: 'After closing a connection, a connection to the same destination appears again.',
                a: 'Closing a connection only ends that one connection; programs open new connections when they need them, which is normal.',
            },
            {
                q: 'The data stops changing after I switch pages or minimize the window.',
                a: 'Refreshing pauses while the page or window is not visible and resumes as soon as you return to this page.',
            },
        ],
    },
    {
        page: 'proxychain',
        name: 'Proxy Chain',
        purpose: 'Links two nodes into a chain: traffic first reaches the entry node, then the exit node connects to the website, and the website sees the exit node\'s IP.',
        tasks: [
            {
                name: 'Choose the entry and exit nodes',
                steps: [
                    'Click the “Entry node” card and, in “Select entry node”, choose a source (“Subscription links”, “Subscription files”, “Node groups”, “External link”).',
                    'Find the node with the drop-down, search and country filter, and click it to select it.',
                    'Click the “Exit node” card in the same way to choose the exit node; the two ends cannot be the same node.',
                ],
            },
            {
                name: 'Use an external link or a rotating proxy',
                steps: [
                    'In the selection window, switch to “External link”.',
                    'Paste a vmess://, vless://, trojan:// or similar link under “Share link”, or enter a socks5:// or http(s):// gateway under “Rotating proxy”, then click “Add”.',
                ],
            },
            {
                name: 'Start the chain',
                steps: [
                    'Make sure the running mode is “Rule” or “Global”.',
                    'Click “Start”; the app switches to the chain\'s own configuration and the status becomes “In effect”.',
                ],
            },
            {
                name: 'Stop the chain',
                steps: [
                    'Click “Stop”; the app switches back to the subscription used before starting, and the status becomes “Stopped”.',
                ],
            },
            {
                name: 'Clear the chain',
                steps: [
                    'If the chain is running, click “Stop” first.',
                    'Click “Clear” and then “Confirm” in the confirmation window; the entry, exit and any saved credentials are discarded.',
                ],
            },
        ],
        states: [
            { term: '“In effect”', meaning: 'The chain is running; the line below shows what is observed, such as “carrying traffic (N)”, “no traffic observed through the chain yet” or “connections are active, but none of them go through the chain”.' },
            { term: '“Not applied”', meaning: 'The entry or exit has changed but has not been started; the line below shows “still to pick” and the missing endpoint.' },
            { term: '“Saved”', meaning: 'The chain is saved but not in effect: “applies when this subscription and mode are active”, or “not in use · another subscription is active”.' },
            { term: '“Attention”', meaning: '“the saved policy group is gone” or “the core state could not be confirmed”; “Stop” and “Clear” remain available.' },
            { term: '“Incomplete”', meaning: 'The entry or exit node is missing, or a condition for starting is not met; the line below asks you to “activate a subscription”, “switch to rule or global mode” or “start the core, then retry”.' },
            { term: '“Stopped” and “Failed”', meaning: '“Stopped”: the chain is not running; “Failed”: the last start, stop or clear did not succeed, and the reason is shown below.' },
            { term: 'Arrow between entry and exit', meaning: 'The arrow animates while the chain is in effect.' },
            { term: '“server addr” tag', meaning: 'The IP on the exit card is the node server\'s address, not a measured exit IP; it appears when the exit cannot be measured.' },
            { term: '“This node no longer matches its source; pick it again to update”', meaning: 'The chain stores the node as it was when picked; the node in its source has since changed (for example the provider changed the password), so pick it again to update.' },
        ],
        faq: [
            {
                q: 'The chain cannot start in direct mode.',
                a: '“Direct” mode does not use proxy chains. Switch to “Rule” or “Global” on the console, then start the chain.',
            },
            {
                q: 'Do the original subscription\'s routing rules still apply after starting?',
                a: 'The chain uses its own configuration: in rule mode, LAN and mainland China websites connect directly and everything else goes through the chain; the original subscription\'s rules are not used while the chain runs and return once you click “Stop” and switch back.',
            },
            {
                q: 'The Proxies page says the group is driven by the proxy chain.',
                a: 'While the chain runs, it controls the related groups. To pick nodes manually, click “Stop” on this page first.',
            },
            {
                q: 'The “Clear” button is unavailable.',
                a: 'A running chain cannot be cleared, and the tooltip reads “The chain is running — stop it first.”; click “Stop” first, then clear it.',
            },
            {
                q: 'What are the limits of a rotating proxy as the exit?',
                a: 'Only socks5:// and http(s):// are supported; this hop carries no UDP, so QUIC and UDP DNS do not leave through it; username and password authentication is required, and since the gateway sees the entry node rather than this computer, IP allow-listing cannot apply.',
            },
            {
                q: 'Stopping says there is no ordinary subscription to switch back to.',
                a: 'Stopping the chain needs an ordinary subscription to switch back to. Import or choose a subscription on “Subscriptions” first.',
            },
        ],
    },
    {
        page: 'ipopt',
        name: 'IP Optimize',
        purpose: 'Finds Cloudflare WARP endpoints (entries) through an existing node (the front node) and turns the results into a subscription: it holds the top entries of the results (“Nodes to create”, 5 by default, at most 10), each node on its own WARP account and named with a flag + WARP · number (the flag follows the data center measured during optimization, for example 🇭🇰 WARP · 1). Select and test them on the Proxies page like any other subscription.',
        tasks: [
            {
                name: 'Optimize through a front node',
                steps: [
                    'In the left column, choose the source type (“Subscription links”, “Subscription files”, “Node groups”) and the source.',
                    'Click a node in the list to use it as the front node; search and the country filter help to find it. Turn on “Download test” if needed.',
                    'Click “Start”; the header shows a progress count and a progress line appears at the top of the results table.',
                    'When the test finishes, click “Create subscription”; it appears in the “IP optimized” section of “Subscriptions” and is named WARP · front node name.',
                    'Testing again with a front node that already has a subscription only records the results and leaves the subscription unchanged; click “Update subscription” to apply them (it is available only when it would change something). Entries that remain keep their number and name, so the selection on the Proxies page stays.',
                    'When you choose another front node in the left column, the right side shows only that node\'s own results.',
                ],
            },
            {
                name: 'Adjust the optimization settings',
                steps: [
                    'Click the “Settings” icon.',
                    'Set “Nodes to create” (1–10), “Per-download cap” (seconds and MB) and “Anti-detection”; you can also bind a “WARP+ key” and see the “WARP account”.',
                    'Click “Save”; settings are saved per task.',
                ],
            },
            {
                name: 'Bind a WARP+ key',
                steps: [
                    'In “Settings”, enter the key and click “Bind”. The app checks it right away with a registered account: a valid key is saved and accounts registered later are bound automatically; an invalid key, a full key or a key that is not WARP+ is not saved, and “Invalid key”, “Key device limit reached” or “Not a WARP+ key” appears. Whether a key is WARP+ follows the account type Cloudflare reports.',
                    'The “WARP+ key” row only shows counts (how many are valid, and how many are pending, if any); the keys themselves are never shown. One key covers up to 5 accounts; when it is full, the next key is used.',
                    'If no account can be bound yet, the key is saved as pending and checked when the next account is registered.',
                ],
            },
            {
                name: 'About WARP accounts',
                steps: [
                    'After you click “Register” in the page header, the app registers WARP accounts in the background one at a time (1 test account and 10 node accounts, about one per minute); the header shows the progress, which also appears in the “WARP account” row of “Settings”. Opening this page registers nothing.',
                    '“Start” stays unavailable until the test account and the node accounts needed for “Nodes to create” are registered; the remaining accounts keep registering in the background.',
                    '“Deregister” deletes all accounts, stops the background registration and deletes the subscriptions created by IP Optimize; click “Register” in the header to start again.',
                ],
            },
            {
                name: 'Stop a test',
                steps: [
                    'While a test is running, click “Stop”.',
                ],
            },
            {
                name: 'Restore excluded addresses',
                steps: [
                    'When the header shows N excluded, click “Restore” next to it.',
                    'Once the list is cleared, those addresses can be picked again on the next run.',
                ],
            },
            {
                name: 'Rebind after the front node is lost',
                steps: [
                    'Click “Rebind” on the card in “Subscriptions”; this page opens and shows “Source node lost”.',
                    'Choose a new front node in the left column and click “Rebind” in the header; the subscription is regenerated from the last results without testing again.',
                ],
            },
            {
                name: 'Verify unusable front nodes again',
                steps: [
                    'Nodes marked “Unusable” in the left column cannot be chosen for now.',
                    'Click the “Verify again” icon to the right of the country filter to clear that source\'s “Unusable” records, then choose again.',
                ],
            },
        ],
        states: [
            { term: 'Estimated time and traffic', meaning: 'The header shows the estimated minutes and the traffic cap, depending on “Nodes to create” and the download cap; once a test starts it becomes a done / total count.' },
            { term: 'Progress line', meaning: 'The thin line at the top of the results table shows the overall progress of the test.' },
            { term: 'Results table', meaning: 'Lists as many entries as “Nodes to create” (the few extra ones tested as backups are not shown). “Rank” is the position in this run; “Node” is the name of the node in the subscription (before a subscription exists it shows the names that will be used); “Data center” is the Cloudflare data center of the entry (— if it could not be identified); “Entry” is the WARP address; “Latency” has a speed color bar; “Download” is the measured download speed (— if the test did not complete; hover to see why).' },
            { term: '“Status” column', meaning: 'A check means usable; hover to see whether it is already in the subscription and why a download test did not complete. A cross means a node of the subscription did not pass the latest test.' },
            { term: 'Rows with a cross at the top', meaning: 'A node of the subscription did not pass this test. The subscription is not changed by itself; “Update subscription” replaces it with a new entry.' },
            { term: 'Green icon on “Create subscription” / “Update subscription”', meaning: 'When a test has finished and the subscription can be created or updated, the button icon turns green and breathes as a reminder to click it.' },
            { term: 'When “Update subscription” is available', meaning: 'Only when clicking it would change the subscription: after testing again the entries changed, more nodes can be created now that accounts are registered, or the node names need their flag. A change of rank alone does not count.' },
            { term: '“Source node lost”', meaning: 'The front node this subscription was built on no longer exists; it must be rebound before testing again.' },
            { term: 'WARP account status', meaning: '“WARP accounts not registered”, “Registering WARP accounts”, “Deregistration pending”, “Rate limited”, “Registration status unknown” and “Not all upgraded” appear as yellow badges, with matching actions such as “Register”, “Retry” and “Remove locally”; “Rate limited” shows when registration resumes, and no account is registered until then; “Not all upgraded” means a key still has room but an account could not be bound.' },
            { term: '“WARP account” row', meaning: 'While registering, it shows how many accounts are registered and how many are WARP+; once all are registered, it shows the WARP+ count or “Free”.' },
            { term: '“Unusable” in the left column', meaning: 'This front node was recently found unable to reach WARP and cannot be chosen for 24 hours.' },
            { term: 'N excluded', meaning: 'The number of addresses of this task deleted on “Nodes” → “IP Optimize”; they will not be picked again.' },
            { term: 'End states', meaning: 'When a test does not succeed, the app log records why, for example “Stopped”, “Stopped: the network changed”, “The test core is busy”, “The front node cannot reach WARP” or “Tested, but the results could not be saved”.' },
        ],
        faq: [
            {
                q: 'The “Create subscription” button is gray.',
                a: 'A test of the selected front node must first finish successfully with results; a subscription cannot be created while a test is running either. With an existing subscription the button is “Update subscription”, available only when clicking it would change the subscription (for example after a new test).',
            },
            {
                q: 'Why does each node use its own account?',
                a: 'One WARP account connected from several places at once keeps knocking its own sessions off, and latency tests, keep-alives and rule groups all connect at the same time. With one account per node, the nodes can be selected and tested on the Proxies page like any other subscription.',
            },
            {
                q: 'The subscription has fewer nodes than “Nodes to create”.',
                a: 'WARP accounts are still being registered in the background, so the subscription was created with the registered accounts. Once they are complete, click “Update subscription” on this page to add the missing nodes.',
            },
            {
                q: 'What if a node of the subscription stops working?',
                a: 'Switch to another node on the Proxies page, or delete the node on “Nodes” → “IP Optimize”. To get new entries, click “Start” on this page to test again, then click “Update subscription”.',
            },
            {
                q: 'Is the subscription tested again automatically?',
                a: 'No. The subscription holds the results measured when it was created; the app never tests it again or changes it by itself. If a node has problems, click “Start” on this page to test again, then click “Update subscription”. When a WARP account becomes invalid it is registered again in the background, and the matching node in the subscription switches to the new account automatically, keeping its entry and name.',
            },
            {
                q: 'Can I leave this page while a test is running?',
                a: 'Yes. The test runs in the background; switching pages, changing settings or switching subscriptions does not interrupt it. Stopping it, turning TUN on or off, a core restart (for example after repairing the system component), the computer sleeping or a network change ends the run so that the results are not distorted.',
            },
            {
                q: 'With an optimized node, sites such as YouTube do not open, or the browser reports a certificate error.',
                a: 'The domain was resolved to a wrong address on this computer. WARP nodes created by the current version resolve domains inside the tunnel through 1.1.1.1 / 1.0.0.1, and existing optimized subscriptions are updated with this setting at startup; if a site still does not open, switch to another node on the Proxies page, or optimize again and update the subscription.',
            },
            {
                q: 'Switching to an optimized subscription fails while TUN is on.',
                a: 'Older system components removed the key of WireGuard nodes. After upgrading, click “Repair” when the system component shows “Update required” under “Settings” → “System & Compatibility”, or click “Update and turn on” when prompted while turning on TUN.',
            },
            {
                q: 'A node is missing from the left column, or “The front node cannot reach WARP” appears.',
                a: 'A front node must be able to forward UDP. HTTP proxy nodes, nodes chained behind other nodes and nodes bound to a network interface are not listed, and subscriptions created by IP Optimize are not offered as sources; nodes that cannot reach WARP are marked “Unusable”, so choose another front node.',
            },
            {
                q: 'On Linux the header shows “Unavailable while TUN is on”.',
                a: 'On Linux, while TUN is on, the test traffic is also taken over by TUN and the results would be inaccurate, so “Start” and node latency tests are unavailable. Turn TUN off to test; subscriptions already created are not affected and work as usual.',
            },
        ],
    },
    {
        page: 'unlock',
        name: 'Unlock Check',
        purpose: 'Checks whether the current route can use common AI, streaming, music, social, gaming, payment and Hong Kong local services, and whether the exit used for mainland China services is inside China.',
        tasks: [
            {
                name: 'Test all services',
                steps: [
                    'Click the “Test all” icon at the top right of the page.',
                    'Results come back item by item, and each card updates as soon as its test finishes.',
                ],
            },
            {
                name: 'Test one category',
                steps: [
                    'Click the “Check this category” icon on the right of a category frame (such as “Streaming”).',
                ],
            },
            {
                name: 'Re-test a single service',
                steps: [
                    'Click the “Check again” icon at the top right of the service card.',
                ],
            },
            {
                name: 'See why a result was given',
                steps: [
                    'Hover over the info icon next to the status word to see the reason or extra details (such as province, city and carrier, or the DNS server).',
                ],
            },
        ],
        states: [
            { term: '“Supported” (green)', meaning: 'The service can be used; the tooltip may add “Region unknown” or “Only verifies that the site is reachable”.' },
            { term: '“Partly supported” (yellow)', meaning: 'Reachable but with limited content, for example “Original content only”.' },
            { term: '“Not supported” (red)', meaning: 'The current exit cannot use the service; the tooltip gives the reason, such as “The exit region is not served”, “Detected as a proxy” or “The exit IP is banned”.' },
            { term: '“Check failed” (yellow)', meaning: 'The check reached no conclusion, for example a timeout, a failed network connection or a bot check; it does not mean the service is unsupported.' },
            { term: '“Pending” (grey)', meaning: 'Not tested yet.' },
            { term: '“China exit” and “Overseas exit”', meaning: 'Used only in the “China Direct” category: the exit used for mainland China services is inside China (green) or abroad (yellow).' },
            { term: 'Service name color, flag and time', meaning: 'The service name has the same color as the status word; the flag and code show the detected region; on the right is the check time, or “-- --” if never tested.' },
            { term: 'Spinning icons', meaning: 'A spinning refresh icon on a card means that item is being tested; a spinner on a category\'s “Check this category” button means that category is being tested.' },
        ],
        faq: [
            {
                q: 'Why is there no Gemini check?',
                a: 'Whether Gemini works depends on information a web page cannot provide, such as the account, so the result was unreliable and the check was removed. The Gemini sub-group in “Group Rules” is kept; check whether it works by visiting it yourself.',
            },
            {
                q: 'I changed the node, but the results did not change.',
                a: 'Checks are sent according to the routing rules; for example Netflix goes through the “Streaming” group (or a Netflix sub-group if you added one). Changing the node in “Proxy” does not affect groups that do not follow it; change the node of the relevant group on the “Proxies” page and test again.',
            },
            {
                q: 'A result shows “Check failed”.',
                a: 'Hover over the info icon for the reason (such as a timeout, a failed network connection or a bot check). A failed check does not mean the service is unsupported; click “Check again” later.',
            },
            {
                q: 'A service shows “Supported” but still does not work.',
                a: 'Some items can only verify that the website opens (the tooltip says “Only verifies that the site is reachable”); account-level restrictions cannot be detected by the test.',
            },
            {
                q: 'The “China Direct” category shows “Overseas exit”.',
                a: 'Traffic to mainland China services is not going direct. Make sure the running mode is not “Global”, and check that the group handling mainland China sites (“China Direct” among the preset groups) is set to direct.',
            },
            {
                q: 'The Apple TV+ result differs from the other streaming services.',
                a: 'Apple TV+ is checked through Apple\'s region service and uses the nodes of the “Apple” group, as the tooltip explains.',
            },
        ],
    },
    {
        page: 'logs',
        name: 'Logs',
        purpose: 'Shows the core log and the app log for troubleshooting failed connections, subscription updates, mode switches and similar issues; logs can be searched, filtered and exported, and how they are kept can be set.',
        tasks: [
            {
                name: 'View the core log',
                steps: [
                    'Open the “Core logs” tab; the page shows the newest 2000 lines right away and keeps appending new ones.',
                    'Scrolling up stops following automatically and scrolling back to the bottom resumes it; you can also toggle “Auto scroll”.',
                ],
            },
            {
                name: 'Filter and search',
                steps: [
                    'Click “All”, “Warn” or “Error” to filter by level; “Warn” includes warnings and everything more severe.',
                    'Click the “Connections” toggle to show or hide the routing line logged for each connection; it is available only under “All”.',
                    'Click the magnifier and type in “Search logs...”; the search also matches hidden connection lines.',
                ],
            },
            {
                name: 'View the app log',
                steps: [
                    'Open the “App logs” tab to see the results of operations and background events since the app started.',
                    'Filter with “All”, “Warn”, “Error” or “Fatal”.',
                ],
            },
            {
                name: 'Clear the current view',
                steps: [
                    'Click “Clear logs” to empty the current tab.',
                    'Cleared core log lines do not come back during this run of the app; when you return to the page, it continues from where you cleared.',
                ],
            },
            {
                name: 'Export logs',
                steps: [
                    'Click the “Export” icon and choose “From”, “To” and “Log level”.',
                    'Click “Export app logs”, “Export core logs” or “Export all”, or click “Open log folder”.',
                ],
            },
            {
                name: 'Set how logs are kept',
                steps: [
                    'Click the “Log settings” icon and, on the “App logs” or “Core logs” tab, turn on “Persist app logs” or “Persist core logs”.',
                    'Set “Retention days” (1–30 days) and “Max file size” (1–500 MB), then click “Done”.',
                ],
            },
        ],
        states: [
            { term: 'Level labels and color bars', meaning: 'Core log lines are DEBUG (grey), INFO (blue), WARN (yellow) and ERROR (red), and the bar on the left of each line has the same color; the app log also has SUCCESS (green) and FATAL.' },
            { term: 'Line count', meaning: 'On the right, “N lines”; when lines are filtered or hidden, “visible / total lines”.' },
            { term: 'The “Connections” toggle', meaning: 'Highlighted with an eye icon: shown; not highlighted with a crossed-out eye: hidden (the default); greyed out when “Warn” or “Error” is selected. The tooltip reads, for example, “Connection lines: hidden · click to show”.' },
            { term: 'Connection-failure warnings', meaning: 'The routing line for each connection is info level and can be hidden; failed connections are logged at warning level and are always shown.' },
            { term: '“Auto scroll” highlighted', meaning: 'The view is following the newest lines.' },
            { term: 'Red dot next to “Logs” in the sidebar', meaning: 'Shown when the app log receives a new warning or error while you are on another page; it disappears when you open this page.' },
            { term: 'What is kept', meaning: 'Memory holds the newest 2000 ordinary lines plus the newest 2000 warnings and errors kept separately, so ordinary lines cannot push them out; search runs over this content.' },
            { term: 'While the window is hidden', meaning: 'Reading pauses while the window is hidden and catches up as soon as it is shown again.' },
            { term: 'Log files', meaning: 'With “Persist core logs” on, core log files are split by the actual time of writing: after midnight, lines go to the new day\'s file, and once “Max file size” is reached they continue in a new numbered file; exporting by date follows these files.' },
        ],
        faq: [
            {
                q: 'Exporting says “No logs to export”.',
                a: 'Log persistence is off by default, so there are no log files on disk yet. Click “Open log settings” to turn persistence on; logs produced from then on can be exported.',
            },
            {
                q: 'After turning on “Persist core logs”, nothing is written to a file right away.',
                a: 'When the core does not run through the system component, the setting takes effect the next time the core starts; when it runs through the system component, it takes effect immediately.',
            },
            {
                q: 'How can I see which group a website used?',
                a: 'Search for the domain under “All”; the search also matches hidden connection lines, and the routing line shows the matched rule and the group used.',
            },
            {
                q: 'Where should I look when a website does not open?',
                a: 'Select “Warn” and look for failed connections that start with “[TCP] dial” and contain error; they show the failing group and the reason.',
            },
            {
                q: 'The log settings were not saved.',
                a: 'When saving fails, the app log records “Log settings were not saved” with the reason, and the switches and boxes return to the last saved values; out-of-range numbers are changed to the nearest limit automatically.',
            },
            {
                q: 'The app log only shows this run.',
                a: 'The “App logs” tab only shows records held in memory; with “Persist app logs” on, earlier records can be obtained through “Export”.',
            },
        ],
    },
    {
        page: 'skin',
        name: 'Skins',
        purpose: 'Use a preset picture or your own image as the background of the interface, and adjust card transparency, blur and text color.',
        tasks: [
            {
                name: 'Use a preset skin',
                steps: [
                    'Under “Preset skins”, click “Bunny outing”, “Easy green” or “Doraemon”.',
                    'To return to the theme colors, click “No skin”.',
                ],
            },
            {
                name: 'Import your own image',
                steps: [
                    'Under “My image”, click “Import image” or an empty slot and choose a PNG, JPG, WebP or GIF image (up to 10 MB).',
                    'The image is cropped and compressed on import and applied right away.',
                    'Up to 3 images are kept; importing a fourth removes the oldest one.',
                ],
            },
            {
                name: 'Delete an image',
                steps: [
                    'Click “Delete this image” at the top right of the image card and confirm.',
                ],
            },
            {
                name: 'Adjust the display',
                steps: [
                    'With a skin on, drag the “Card transparency”, “Card blur” and “Image blur” sliders under “Display”.',
                    'With your own image, choose “Auto”, “Light” or “Dark” under “Text color”.',
                ],
            },
        ],
        states: [
            { term: 'Highlighted skin card', meaning: 'The skin in use.' },
            { term: '“Dark text” and “Light text”', meaning: 'Notes on preset skin cards showing the text color the skin uses; your own images show “Text color follows the image”.' },
            { term: 'The “Display” section', meaning: 'Appears only while a skin is on; “Text color” appears only with your own image.' },
            { term: 'Slider ranges', meaning: '“Card transparency” is 45%–100% (default 70%); “Card blur” and “Image blur” are 0–20 px (“Card blur” defaults to 6 px).' },
            { term: '“Theme” greyed out on the console', meaning: 'While a skin is on, the skin decides the colors; choose “No skin” on this page to get the theme back.' },
            { term: '“Background opacity” greyed out', meaning: 'While a skin is on, the window does not show the desktop; use “Card transparency” instead.' },
        ],
        faq: [
            {
                q: 'I cannot change the theme after turning on a skin.',
                a: 'While a skin is on, the skin decides the colors. Choose “No skin” on this page to bring back the “Light”, “Dark” and “Pink” themes.',
            },
            {
                q: 'System load rises with a GIF image.',
                a: 'An animated GIF skin keeps using CPU / GPU while it is shown; use a still image instead.',
            },
            {
                q: 'I deleted the image in use.',
                a: 'After the image in use is deleted, the interface switches back to “No skin”.',
            },
            {
                q: 'The image does not look sharp.',
                a: 'Use a high-resolution image; the recommended resolution is given below “My image”. Images are cropped and compressed automatically on import.',
            },
        ],
    },
    {
        page: 'settings',
        name: 'Settings',
        purpose: 'Gathers the settings for the interface, proxy behaviour, network, core and data updates, and system integration; the tabs appear as icons at the top of the page, and hovering shows their names.',
        tasks: [
            {
                name: 'Appearance',
                steps: [
                    'Under “Appearance”, use “Language” to switch between “English” and “简体中文”.',
                    'On Windows and Linux, drag “Background opacity”; on Windows, turn on “Tray speed readout” and click the preview icon next to it to see the tray effect.',
                ],
            },
            {
                name: 'Proxy Behavior',
                steps: [
                    'After turning on “Node scoring”, click the “Configure” icon next to it to adjust the scoring; the “Proxies” page then offers “Select best node” and “Smart” sorting.',
                    '“Auto latency test” regularly tests the nodes of the control group while “Node scoring” is on.',
                    'Set “Latency test timeout” between 1000 and 30000 ms (default 10000).',
                ],
            },
            {
                name: 'Network: DNS and certificates',
                steps: [
                    'Turn on “DNS rewrite (anti-leak)” and click “Configure” to set “Nameservers (DoH)”, “Fallback servers (DoH)” and “Node server resolver”; empty fields use the subscription\'s own or the product default settings.',
                    '“Default uTLS fingerprint” and “Skip TLS verification” apply to nodes that do not set these two items themselves.',
                ],
            },
            {
                name: 'Network: proxy bypass, environment variables and port forwarding',
                steps: [
                    'On the “Proxy bypass” line, click “Edit” and enter one direct-connect host or pattern per line (system-proxy mode only).',
                    'On the “Copy proxy environment variables” line, click “Copy” for use in a terminal; the “Configure” icon next to it chooses the shell format.',
                    'On the “Port forwarding” line, click “Add port forwarding” and enter the protocol, listen address and target address.',
                    'On the “Network optimization” line, click “Apply” and approve when prompted to tune the system TCP parameters; once applied, the same button becomes “Revert”.',
                ],
            },
            {
                name: 'Core & Updates',
                steps: [
                    'The “Current version” line shows the app version. Updates are checked about 1 minute after startup and then daily, and right away when you open this tab if no check has run yet; when the status dot is green, click “Update now” to download, verify and install the new version, after which the app restarts.',
                    'When the status dot on the “Core version” line is green, click “Update now” to update the core.',
                    'On the “GeoIP database” line, click “Update now” to update both the GeoIP database and the rule library; when the download finishes, click “Apply now” to restart the core (the connection drops briefly).',
                    'On the “Rule library” line, turn on “Auto update” and choose “Daily”, “Every 3 days” or “Weekly”.',
                    'Turn on “AdGuard DNS filter” to block ad and tracking domains for every node group and combined subscription; “AdGuard auto update” can be set separately.',
                ],
            },
            {
                name: 'System & Compatibility',
                steps: [
                    'On the “Global shortcuts” line, click “Configure” to set shortcuts.',
                    'Check the status on the “System component (TUN)” line and click “Repair” or “Uninstall” as needed; on Linux, click “Revoke” on the “TUN authorization” line.',
                    'On Windows, click “Open tool” on the “UWP loopback exemption” line and tick the Store apps that should use the local proxy.',
                    'Turn on “Show advanced options” to show advanced items such as process matching, DNS compatibility mode and log level; “Restore defaults” returns the settings to their defaults.',
                ],
            },
            {
                name: 'User Guide',
                steps: [
                    'Click the “User Guide” icon at the top, choose a page in the left column, and the right column shows its purpose, common tasks, states and frequently asked questions.',
                    'The content follows the interface language.',
                ],
            },
            {
                name: 'About',
                steps: [
                    'Click “About” to see the features, supported protocols, supported platforms, the core version and the license with the source address.',
                ],
            },
        ],
        states: [
            { term: 'Tab icons', meaning: 'In order: “Appearance”, “Proxy Behavior”, “Network”, “Core & Updates”, “System & Compatibility”, “User Guide” and “About”; hover to see the names.' },
            { term: 'System component status', meaning: '“Running” (green breathing dot): TUN can be used; “Not installed · installs when you turn TUN on”; “Update required”, “Needs repair” and “Left over · needs repair” (yellow dot, hover for the reason) need “Repair”; “Status unavailable”: the status cannot be read right now.' },
            { term: 'Status dot on update lines', meaning: 'Green and breathing: a new version is available and “Update now” works; grey: already up to date and “Update now” is disabled; yellow: checking, or the check failed, in which case you can still click to retry. The “Current version” line is also grey before its first check; clicking “Update now” then checks right away.' },
            { term: 'Version details in brackets', meaning: 'Show the current version (“current version → latest version” when an update exists), dates, and “Update available”, “Up to date” or “Check failed”; the “Current version” line shows the app version and “Checking...”, “Up to date”, “New version x.y.z”, “Downloading N%”, “Installing”, “Check failed” or “Download failed”.' },
            { term: '“Downloaded — takes effect after the core restarts”', meaning: 'New rule data has been downloaded; click “Apply now” to restart the core and use it.' },
            { term: 'AdGuard status', meaning: '“Off”, or the number of domains in the list; “Last update failed; the current copy is kept” means the existing list is still in use.' },
            { term: '“Network optimization” status dot', meaning: 'Green: applied (the button shows “Revert”); grey: not applied; hover for per-item details.' },
            { term: '“Not in effect while DNS rewrite and TUN are both off”', meaning: '“DNS mode” (an advanced option) only takes effect while DNS rewrite or TUN is on.' },
        ],
        faq: [
            {
                q: 'After an upgrade, the system component shows “Update required”.',
                a: 'The new system component contains fixes (for example, WireGuard nodes work with TUN on) and has to be installed again. Click “Repair” and approve once: a UAC prompt on Windows, your password on macOS.',
            },
            {
                q: 'Does “Restore defaults” delete my subscriptions?',
                a: 'No. Subscriptions, node selections, the TUN / system proxy switches and the language are kept; everything else returns to its default.',
            },
            {
                q: '“DNS rewrite (anti-leak)” cannot be turned off while TUN is on.',
                a: 'TUN relies on the core\'s DNS module to resolve names, so DNS rewrite stays on while TUN is on. Turn TUN off first to change it.',
            },
            {
                q: 'Custom startup arguments have no effect.',
                a: 'When the core runs through the system component, it does not accept custom startup arguments; they are saved but not applied.',
            },
            {
                q: 'Nothing changed after updating the rule library.',
                a: 'When the download finishes, the status shows “Downloaded — takes effect after the core restarts”; click “Apply now” to restart the core, which drops the connection briefly.',
            },
            {
                q: 'Some settings are missing on my system.',
                a: 'macOS windows do not support transparency, so there is no “Background opacity”; “Tray speed readout” and “UWP loopback exemption” are Windows only; Linux uses “TUN authorization” instead of “System component (TUN)”; global shortcuts are not available in Linux Wayland sessions.',
            },
        ],
    },
];
