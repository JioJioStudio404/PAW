// @ts-check
/**
 * Per-line node-import results, shown IN PLACE in the import dialog.
 *
 * The backend (`node_store_import`) returns one item per candidate line: imported, duplicate, or
 * rejected with a machine-readable reason. Before this a partial rejection closed the dialog and
 * left only a count in the message centre (which no longer pops up), so the user could not see
 * which line failed, or why. Both import dialogs (nodes page, subscriptions page) render through
 * this one module, so they cannot drift apart.
 *
 * Every node string is set with `textContent` — reasons can carry the core's own words.
 */

/** @typedef {{code: string, scheme?: string, message?: string, param?: string, value?: string, kind?: string, what?: string}} RejectReason */

/** `snippet_malformed.what` → translation key. */
const SNIPPET_WHAT = {
    syntax: 'importSnippetWhatSyntax',
    no_nodes: 'importSnippetWhatNoNodes',
    not_mapping: 'importSnippetWhatNotMapping',
    missing_type: 'importSnippetWhatMissingType',
    missing_name: 'importSnippetWhatMissingName',
    missing_field: 'importSnippetWhatMissingField',
    // 配置文件(OpenVPN / WireGuard)
    credentials: 'importSnippetWhatCredentials',
    missing_ca: 'importSnippetWhatMissingCa',
    cert_key_pair: 'importSnippetWhatCertKeyPair',
    missing_remote: 'importSnippetWhatMissingRemote',
    unreadable: 'importSnippetWhatUnreadable',
    not_config: 'importSnippetWhatNotConfig',
};
/** @typedef {{index: number, scheme: string, name: string|null, outcome: 'imported'|'duplicate'|'rejected', reason: RejectReason|null, ignored?: string[]}} ImportItem */
/** @typedef {{added: number, skipped: number, rejected: number, total: number, items: ImportItem[]}} ImportResult */

/**
 * @param {string|undefined} template
 * @param {string} fallback
 * @param {Record<string, string|number>} values
 */
function fill(template, fallback, values) {
    return Object.entries(values).reduce(
        (text, [key, value]) => text.split(`{${key}}`).join(String(value)),
        template || fallback,
    );
}

/**
 * Translated, credential-free explanation of one rejection.
 * @param {RejectReason|null|undefined} reason
 * @param {any} t current translation table
 */
export function describeRejectReason(reason, t) {
    const scheme = reason?.scheme || '?';
    switch (reason?.code) {
        case 'core_unsupported':
            return fill(t.importRejectCoreUnsupported, 'The mihomo core does not support {scheme}://', { scheme });
        case 'client_private':
            return fill(t.importRejectClientPrivate, "{scheme}:// is another client's private format — export the node as a standard share link there", { scheme });
        case 'unknown_scheme':
            return fill(t.importRejectUnknownScheme, '{scheme}:// is not a known proxy protocol', { scheme });
        case 'malformed':
            return fill(t.importRejectMalformed, 'The {scheme}:// link could not be parsed', { scheme });
        case 'unsupported_param':
            return fill(t.importRejectUnsupportedParam, '{scheme}: {param}={value} cannot be expressed in mihomo', {
                scheme,
                param: reason?.param || '?',
                value: reason?.value || '',
            });
        case 'core_rejected':
            return fill(t.importRejectCoreRejected, 'Rejected by the core: {message}', { message: reason?.message || '' });
        case 'snippet_malformed': {
            const whatKey = /** @type {Record<string, string>} */ (SNIPPET_WHAT)[reason?.what || ''];
            return fill(t.importRejectSnippetMalformed, 'The {scheme} snippet is not a readable node: {what}', {
                scheme,
                what: (whatKey && t[whatKey]) || reason?.what || '?',
            });
        }
        case 'type_unsupported':
            return fill(t.importRejectTypeUnsupported, 'The mihomo core has no node type {kind}', { kind: reason?.kind || '?' });
        case 'builtin_policy':
            return fill(t.importRejectBuiltinPolicy, '{kind} is a built-in policy, not a node', { kind: reason?.kind || '?' });
        case 'use_snippet':
            return fill(t.importRejectUseSnippet, '{scheme}:// has no share-link format the core reads — paste it as a YAML snippet', { scheme });
        case 'fetch_failed':
            return fill(t.importRejectFetchFailed, 'The {scheme}:// dynamic key could not be fetched: {message}', {
                scheme,
                message: reason?.message || '',
            });
        // 订阅地址(明文 / base64 编码 / sub://)不是节点 —— 说清去哪儿加。
        case 'subscription_url':
            return t.importRejectSubscriptionUrl || 'This is a subscription address, not a node — add it under Subscriptions';
        default:
            return t.importRejectOther || 'Rejected';
    }
}

/**
 * One-line summary for the message centre and the results header.
 * @param {ImportResult} result
 * @param {any} t
 */
export function importSummary(result, t) {
    return fill(t.importResultSummary, 'Imported {added} · duplicates {skipped} · rejected {rejected}', {
        added: result.added,
        skipped: result.skipped,
        rejected: result.rejected,
    });
}

/**
 * Does any line carry parameters that were ignored? Such a result is worth
 * keeping on screen even when nothing was rejected: if a node then fails to connect, the ignored
 * names are the first thing to look at.
 * @param {ImportResult} result
 */
export function hasIgnoredParams(result) {
    return (result.items || []).some((item) => item.outcome !== 'rejected' && (item.ignored?.length || 0) > 0);
}

/**
 * Render the per-line list into `container` (replacing any previous run's list).
 * @param {HTMLElement} container
 * @param {ImportResult} result
 * @param {any} t
 */
export function renderNodeImportResults(container, result, t) {
    container.replaceChildren();
    container.hidden = false;

    const head = document.createElement('div');
    head.className = 'dialog-import-results-head';
    head.textContent = importSummary(result, t);
    const hint = document.createElement('div');
    hint.className = 'dialog-import-results-hint';
    hint.textContent = (Number(result.rejected) || 0) > 0
        ? (t.importResultKeepOpen || 'Rejected lines are listed below — fix them and import again, or close.')
        : (t.importResultIgnoredHint || 'Imported. Some links carried parameters PAW does not use — they are marked below; if a node does not connect, look there first.');
    container.append(head, hint);

    const list = document.createElement('ul');
    list.className = 'dialog-import-results-list';
    for (const item of result.items || []) {
        const row = document.createElement('li');
        row.className = `dialog-import-result dialog-import-result-${item.outcome}`;
        const where = document.createElement('span');
        where.className = 'dialog-import-result-where';
        where.textContent = `${fill(t.importItemIndex, '#{index}', { index: item.index })} · ${item.scheme}`;
        const what = document.createElement('span');
        what.className = 'dialog-import-result-what';
        if (item.outcome === 'rejected') {
            what.textContent = describeRejectReason(item.reason, t);
        } else {
            const label = item.outcome === 'imported'
                ? (t.importItemImported || 'Imported')
                : (t.importItemDuplicate || 'Duplicate, skipped');
            what.textContent = item.name ? `${label} · ${item.name}` : label;
            // 只列参数名(后端从不下发值)。
            if (item.ignored?.length) {
                what.textContent += ` · ${fill(t.importItemIgnored, 'ignored: {names}', { names: item.ignored.join(', ') })}`;
            }
        }
        row.append(where, what);
        list.appendChild(row);
    }
    container.appendChild(list);
}
