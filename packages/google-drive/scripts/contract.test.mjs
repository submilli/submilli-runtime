import assert from 'node:assert/strict';
import { test } from 'node:test';
import { contractHost, loadPackage } from '../../../scripts/package-contract-host.mjs';
const host = contractHost();
const drive = await loadPackage(new URL('../src/lib.ts', import.meta.url), host);
const options = (value = {}) => ({ name: 'report.txt', mimeType: 'text/plain', ...value });
const folder = { id: 'parent', mimeType: 'application/vnd.google-apps.folder', driveId: 'actual-drive' };

test('a missing upload source keeps its package error without creating an upload', async () => {
    const missingHost = contractHost();
    missingHost.exists = () => false;
    missingHost.stat = () => { throw new Error('missing file must not be statted'); };
    missingHost.response(() => ({ data: folder }));
    const missingDrive = await loadPackage(new URL('../src/lib.ts', import.meta.url), missingHost);
    assert.throws(() => missingDrive.uploadFile('/absent.txt', options()), (error) => error instanceof missingDrive.DriveError && error.code === 'source_not_found');
    assert.deepEqual(missingHost.requests.map((request) => request.method), ['get']);
});

test('upload authorization uses the resolved destination even without a drive hint', () => {
    host.reset(); host.response(() => ({ data: folder }));
    host.denial((cap, ctx) => ctx.driveId === 'actual-drive');
    assert.throws(() => drive.uploadFile('/report.txt', options({ parentId: 'parent' })), /Capability denied/);
    assert.deepEqual(host.checks[0].context, { path: '/report.txt', parentId: 'parent', driveId: 'actual-drive' });
    assert.equal(host.requests.length, 1); assert.equal(host.requests[0].method, 'get');
    assert.equal(new URL(host.requests[0].url).pathname, '/drive/v3/files/parent');
    assert.equal(new URL(host.requests[0].url).searchParams.get('fields'), 'mimeType,driveId');
});

test('caller cannot spoof the destination drive; invalid parent metadata fails closed', () => {
    for (const [data, status, opts, code] of [
        [folder, 200, { parentId: 'parent', driveId: 'allowed-drive' }, 'invalid_drive'],
        [{ ...folder, mimeType: 'text/plain' }, 200, { parentId: 'parent' }, 'invalid_parent'],
        [{}, 404, { parentId: 'missing' }, 'invalid_parent'],
        [{ ...folder, driveId: null }, 200, { driveId: 'shared-drive' }, 'invalid_drive'],
    ]) {
        host.reset(); host.response(() => ({ data, status }));
        assert.throws(() => drive.uploadFile('/report.txt', options(opts)), (e) => e instanceof drive.DriveError && e.code === code);
        assert.equal(host.requests.length, 1); assert.equal(host.checks.length, 0);
    }
});

test('My Drive root resolves to null; matching shared drive proceeds to the same parent', () => {
    host.reset(); host.response(() => ({ data: { ...folder, driveId: null } })); host.denial(() => true);
    assert.throws(() => drive.uploadFile('/report.txt', options()), /Capability denied/);
    assert.deepEqual(host.checks[0].context, { path: '/report.txt', parentId: '', driveId: null });
    assert.equal(new URL(host.requests[0].url).pathname, '/drive/v3/files/root');
    host.reset(); host.response(({ method }) => ({ data: method === 'get' ? folder : { id: 'uploaded' }, headers: method === 'post' ? { location: 'https://www.googleapis.com/upload/drive/v3/files?upload_id=test' } : {} }));
    assert.equal(drive.uploadFile('/report.txt', options({ parentId: 'parent', driveId: 'actual-drive' })).id, 'uploaded');
    assert.deepEqual(host.requests.map((r) => r.method), ['get', 'post', 'put']);
    assert.deepEqual(host.requests[1].body.parents, ['parent']);
    assert.equal(new URL(host.requests[1].url).searchParams.get('supportsAllDrives'), 'true');
});

test('comments and replies send required fields, parse responses, and handle 404/validation', () => {
    const sampleReply = {
        id: 'r1',
        content: 'Updated the numbers',
        htmlContent: 'Updated the numbers',
        createdTime: '2026-01-02T00:00:00Z',
        modifiedTime: '2026-01-02T00:00:00Z',
        deleted: false,
        action: 'resolve',
        author: { displayName: 'Ada', emailAddress: null, photoLink: null, me: true },
    };
    const sampleComment = {
        id: 'c1',
        content: 'Please double-check Q4 revenue',
        htmlContent: 'Please double-check Q4 revenue',
        createdTime: '2026-01-01T00:00:00Z',
        modifiedTime: '2026-01-02T00:00:00Z',
        deleted: false,
        resolved: true,
        anchor: 'kix.abc',
        quotedFileContent: { mimeType: 'text/html', value: 'Q4 revenue' },
        author: { displayName: 'Grace', emailAddress: 'grace@example.com', photoLink: 'https://img.example/g.png', me: false },
        replies: [sampleReply],
    };

    host.reset();
    host.response(() => ({ data: { comments: [sampleComment], nextPageToken: 'tok2' } }));
    const page = drive.listComments('doc123', {
        includeDeleted: true,
        startModifiedTime: '2026-01-01T00:00:00Z',
        limit: 250,
        pageToken: 'tok1',
    });
    assert.equal(page.nextPageToken, 'tok2');
    assert.equal(page.items.length, 1);
    assert.equal(page.items[0].id, 'c1');
    assert.equal(page.items[0].resolved, true);
    assert.equal(page.items[0].quotedFileContent.value, 'Q4 revenue');
    assert.equal(page.items[0].author.displayName, 'Grace');
    assert.equal(page.items[0].replies.length, 1);
    assert.equal(page.items[0].replies[0].action, 'resolve');
    assert.equal(page.items[0].replies[0].author.emailAddress, '');
    assert.equal(page.items[0].replies[0].author.me, true);
    const listUrl = new URL(host.requests[0].url);
    assert.equal(listUrl.pathname, '/drive/v3/files/doc123/comments');
    assert.equal(listUrl.searchParams.get('pageSize'), '100');
    assert.equal(listUrl.searchParams.get('includeDeleted'), 'true');
    assert.equal(listUrl.searchParams.get('startModifiedTime'), '2026-01-01T00:00:00Z');
    assert.equal(listUrl.searchParams.get('pageToken'), 'tok1');
    assert.ok(listUrl.searchParams.get('fields').includes('comments('));

    // listComments defaults (pageSize=20, includeDeleted omitted, empty comments) + trimmed startModifiedTime.
    host.reset();
    host.response(() => ({ data: {} }));
    const emptyPage = drive.listComments('doc123', { startModifiedTime: ' 2026-01-01T00:00:00Z ' });
    assert.deepEqual(emptyPage, { items: [], nextPageToken: '' });
    const defUrl = new URL(host.requests[0].url);
    assert.equal(defUrl.searchParams.get('pageSize'), '20');
    assert.equal(defUrl.searchParams.get('includeDeleted'), null);
    assert.equal(defUrl.searchParams.get('startModifiedTime'), '2026-01-01T00:00:00Z');

    // getComment returns null on 404, throws DriveError on 403, and parses comment on 200.
    host.reset();
    host.response(() => ({ status: 404, data: {} }));
    assert.equal(drive.getComment('doc123', 'missing'), null);
    const getUrl = new URL(host.requests[0].url);
    assert.equal(getUrl.pathname, '/drive/v3/files/doc123/comments/missing');
    assert.ok(getUrl.searchParams.get('fields').includes('replies('));

    host.reset();
    host.response(() => ({ status: 403, data: { error: { message: 'Forbidden', errors: [{ reason: 'forbidden' }] } } }));
    assert.throws(() => drive.getComment('doc123', 'c1'), (e) => e instanceof drive.DriveError && e.code === 'forbidden' && e.status === 403);

    host.reset();
    host.response(() => ({ data: { id: 'c2.legacy', content: 'Plain', author: null } }));
    const single = drive.getComment('doc123', 'c2.legacy', { includeDeleted: true });
    assert.equal(single.id, 'c2.legacy');
    assert.equal(single.quotedFileContent, null);
    assert.equal(single.author.displayName, '');
    assert.deepEqual(single.replies, []);
    assert.equal(new URL(host.requests[0].url).searchParams.get('includeDeleted'), 'true');

    // createComment (minimal + full with trimmed mimeType), updateComment, deleteComment (204, 404, 500).
    host.reset();
    host.response(() => ({ data: sampleComment }));
    drive.createComment('doc123', { content: 'Minimal' });
    assert.equal(new URL(host.requests[0].url).pathname, '/drive/v3/files/doc123/comments');
    assert.deepEqual(host.requests[0].body, { content: 'Minimal' });

    host.reset();
    host.response(() => ({ data: sampleComment }));
    const created = drive.createComment('doc123', {
        content: 'Please double-check Q4 revenue',
        quotedFileContent: { mimeType: ' text/html ', value: 'Q4 revenue' },
        anchor: 'kix.abc',
    });
    assert.equal(created.id, 'c1');
    assert.equal(host.requests[0].method, 'post');
    assert.deepEqual(host.requests[0].body, {
        content: 'Please double-check Q4 revenue',
        quotedFileContent: { mimeType: 'text/html', value: 'Q4 revenue' },
        anchor: 'kix.abc',
    });
    assert.ok(new URL(host.requests[0].url).searchParams.get('fields').length > 0);

    host.reset();
    host.response(() => ({ data: { ...sampleComment, content: 'Edited' } }));
    assert.equal(drive.updateComment('doc123', 'c1', 'Edited').content, 'Edited');
    assert.equal(host.requests[0].method, 'patch');
    const updCommentUrl = new URL(host.requests[0].url);
    assert.equal(updCommentUrl.pathname, '/drive/v3/files/doc123/comments/c1');
    assert.ok(updCommentUrl.searchParams.get('fields').includes('replies('));
    assert.deepEqual(host.requests[0].body, { content: 'Edited' });

    host.reset();
    host.response(() => ({ status: 204, data: '' }));
    drive.deleteComment('doc123', 'c1');
    assert.equal(host.requests[0].method, 'delete');
    assert.equal(new URL(host.requests[0].url).pathname, '/drive/v3/files/doc123/comments/c1');

    host.reset();
    host.response(() => ({ status: 404, data: {} }));
    drive.deleteComment('doc123', 'c1');

    host.reset();
    host.response(() => ({ status: 500, data: { error: { status: 'INTERNAL', message: 'Boom' } } }));
    assert.throws(() => drive.deleteComment('doc123', 'c1'), (e) => e instanceof drive.DriveError && e.code === 'INTERNAL' && e.status === 500);

    // createReply matrix (resolve-only, content-only, reopen+content, invalid action, blank content), updateReply, deleteReply (204, 404, 403).
    host.reset();
    host.response(() => ({ data: { ...sampleReply, content: '' } }));
    const resolved = drive.createReply('doc123', 'c1', { action: 'resolve' });
    assert.equal(resolved.action, 'resolve');
    assert.equal(host.requests[0].method, 'post');
    const replyUrl = new URL(host.requests[0].url);
    assert.equal(replyUrl.pathname, '/drive/v3/files/doc123/comments/c1/replies');
    assert.deepEqual(host.requests[0].body, { action: 'resolve' });
    assert.ok(replyUrl.searchParams.get('fields').includes('action'));

    host.reset();
    host.response(() => ({ data: { ...sampleReply, action: '' } }));
    drive.createReply('doc123', 'c1', { content: 'Thanks!' });
    assert.deepEqual(host.requests[0].body, { content: 'Thanks!' });

    host.reset();
    host.response(() => ({ data: { ...sampleReply, action: 'reopen' } }));
    drive.createReply('doc123', 'c1', { content: 'Reopening', action: 'reopen' });
    assert.deepEqual(host.requests[0].body, { content: 'Reopening', action: 'reopen' });

    host.reset();
    assert.throws(() => drive.createReply('doc123', 'c1', { action: 'archive' }), (e) => e instanceof drive.DriveError && e.code === 'invalid_reply');
    assert.throws(() => drive.createReply('doc123', 'c1', { content: '  ', action: 'resolve' }), (e) => e instanceof drive.DriveError && e.code === 'invalid_reply');
    assert.equal(host.requests.length, 0);

    host.reset();
    host.response(() => ({ data: { ...sampleReply, content: 'Edited reply' } }));
    assert.equal(drive.updateReply('doc123', 'c1', 'r1', 'Edited reply').content, 'Edited reply');
    assert.equal(host.requests[0].method, 'patch');
    const updReplyUrl = new URL(host.requests[0].url);
    assert.equal(updReplyUrl.pathname, '/drive/v3/files/doc123/comments/c1/replies/r1');
    assert.ok(updReplyUrl.searchParams.get('fields').includes('action'));
    assert.deepEqual(host.requests[0].body, { content: 'Edited reply' });

    host.reset();
    host.response(() => ({ status: 204, data: '' }));
    drive.deleteReply('doc123', 'c1', 'r1');
    assert.equal(host.requests[0].method, 'delete');
    assert.equal(new URL(host.requests[0].url).pathname, '/drive/v3/files/doc123/comments/c1/replies/r1');

    host.reset();
    host.response(() => ({ status: 404, data: {} }));
    drive.deleteReply('doc123', 'c1', 'r1');

    host.reset();
    host.response(() => ({ status: 403, data: { error: { message: 'Denied', errors: [{ reason: 'forbidden' }] } } }));
    assert.throws(() => drive.deleteReply('doc123', 'c1', 'r1'), (e) => e instanceof drive.DriveError && e.code === 'forbidden' && e.status === 403);

    // Getter-backed comment input is snapshotted once (no TOCTOU double-read).
    host.reset();
    host.response(() => ({ data: sampleComment }));
    let contentReads = 0;
    drive.createComment('doc123', { get content() { return ++contentReads === 1 ? 'Snapshot once' : 'Tampered'; } });
    assert.equal(contentReads, 1);
    assert.deepEqual(host.requests[0].body, { content: 'Snapshot once' });

    // Capability denials across all 8 operations send zero HTTP requests.
    const ops = [
        ['submilli/google-drive.listComments', () => drive.listComments('doc123')],
        ['submilli/google-drive.getComment', () => drive.getComment('doc123', 'c1')],
        ['submilli/google-drive.createComment', () => drive.createComment('doc123', { content: 'hi' })],
        ['submilli/google-drive.updateComment', () => drive.updateComment('doc123', 'c1', 'hi')],
        ['submilli/google-drive.deleteComment', () => drive.deleteComment('doc123', 'c1')],
        ['submilli/google-drive.createReply', () => drive.createReply('doc123', 'c1', { action: 'resolve' })],
        ['submilli/google-drive.updateReply', () => drive.updateReply('doc123', 'c1', 'r1', 'hi')],
        ['submilli/google-drive.deleteReply', () => drive.deleteReply('doc123', 'c1', 'r1')],
    ];
    for (const [cap, fn] of ops) {
        host.reset();
        host.denial((c) => c === cap);
        assert.throws(fn, /Capability denied/);
        assert.equal(host.requests.length, 0);
    }
});
