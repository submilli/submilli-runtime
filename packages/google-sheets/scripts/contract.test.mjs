import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { stripTypeScriptTypes } from 'node:module';
import test from 'node:test';
import { contractHost } from '../../../scripts/package-contract-host.mjs';

const host = contractHost();
const moduleUrls = [
    new URL('../src/errors.ts', import.meta.url),
    new URL('../src/helpers.ts', import.meta.url),
    new URL('../src/parse.ts', import.meta.url),
    new URL('../src/request.ts', import.meta.url),
    new URL('../src/lib.ts', import.meta.url),
];
const sources = await Promise.all(moduleUrls.map(async (url) => {
    const raw = await readFile(url, 'utf8');
    // Strip `submilli:*` and relative imports/re-exports per file before concatenating.
    return raw
        .replace(/^import\s+[\s\S]*?from\s+"submilli:[^"]+";\r?\n/gm, '')
        .replace(/^(?:import|export)\s+(?:type\s+)?[\s\S]*?from\s+"\.\/[^"]+";\r?\n/gm, '');
}));
globalThis.__googleSheetsContractHost = host;
const bindings = 'get, post, put, patch, delete: remove, encodeComponent, decodeComponent, encodeQuery, parse, secrets, check';
const prelude = `const { ${bindings} } = globalThis.__googleSheetsContractHost;\n`;
const sheets = await import(
    `data:text/javascript;base64,${Buffer.from(prelude + stripTypeScriptTypes(sources.join('\n'))).toString('base64')}`,
);

const BASE = 'https://sheets.googleapis.com/v4/';
let routes = [];

function reset() {
    host.reset();
    routes = [];
    host.response((req) => {
        for (const route of routes) {
            if (route.method.toLowerCase() === req.method.toLowerCase() && route.match(req.url)) {
                return route.handler(req);
            }
        }
        return { status: 404, data: { error: { code: 404, status: 'NOT_FOUND', message: 'not found' } } };
    });
}

function on(method, suffix, handler) {
    routes.push({
        method,
        match: (url) => url === BASE + suffix,
        handler: typeof handler === 'function' ? handler : () => handler,
    });
}

test('getSpreadsheet normalizes URLs, parses full grid/styles/rules/charts, and maps 404 to null', () => {
    reset();
    on('GET', 'spreadsheets/ss1?includeGridData=true&ranges=Deals!A1%3AB2', {
        status: 200,
        data: {
            spreadsheetId: 'ss1',
            spreadsheetUrl: 'https://docs.google.com/spreadsheets/d/ss1/edit',
            properties: { title: 'Revenue', locale: 'en_US', autoRecalc: 'ON_CHANGE', timeZone: 'UTC' },
            namedRanges: [{ namedRangeId: 'nr1', name: 'Totals', range: { sheetId: 0, startRowIndex: 1, endRowIndex: 3, startColumnIndex: 1, endColumnIndex: 2 } }],
            sheets: [{
                properties: {
                    sheetId: 0,
                    title: 'Deals',
                    index: 0,
                    sheetType: 'GRID',
                    tabColorStyle: { rgbColor: {} },
                    gridProperties: { rowCount: 100, columnCount: 26, frozenRowCount: 1, frozenColumnCount: 0, hideGridlines: false },
                },
                data: [{
                    startRow: 0,
                    startColumn: 0,
                    rowData: [{
                        values: [{
                            userEnteredValue: { formulaValue: '=SUM(B2:B5)' },
                            effectiveValue: { numberValue: 42 },
                            formattedValue: '$42.00',
                            hyperlink: 'https://example.com',
                            note: 'Total',
                            userEnteredFormat: {
                                backgroundColorStyle: { rgbColor: { red: 1, green: 0, blue: 0 } },
                                numberFormat: { type: 'CURRENCY', pattern: '$#,##0.00' },
                                horizontalAlignment: 'RIGHT',
                                verticalAlignment: 'MIDDLE',
                                wrapStrategy: 'WRAP',
                                padding: { top: 2, bottom: 2 },
                                borders: { top: { style: 'SOLID', colorStyle: { rgbColor: { red: 0, green: 0, blue: 1 } } } },
                                textFormat: { bold: true, fontSize: 11, fontFamily: 'Arial', foregroundColorStyle: { rgbColor: {} }, link: { uri: 'https://example.com' } },
                            },
                            dataValidation: { condition: { type: 'NUMBER_GREATER', values: [{ userEnteredValue: '0' }] }, strict: true },
                        }],
                    }],
                }],
                merges: [{ sheetId: 0, startRowIndex: 0, endRowIndex: 1, startColumnIndex: 0, endColumnIndex: 2 }],
                conditionalFormats: [{
                    ranges: [{ sheetId: 0, startRowIndex: 1, endRowIndex: 10 }],
                    booleanRule: {
                        condition: { type: 'NUMBER_LESS', values: [{ userEnteredValue: '0' }] },
                        format: { backgroundColorStyle: { rgbColor: { red: 1, green: 0.8, blue: 0.8 } } },
                    },
                }],
                basicFilter: { range: { sheetId: 0, startRowIndex: 0, endRowIndex: 10 }, sortSpecs: [{ dimensionIndex: 1, sortOrder: 'DESCENDING' }] },
                filterViews: [{ filterViewId: 7, title: 'Open Only', range: { sheetId: 0 }, criteria: { '1': { hiddenValues: ['Closed'] } } }],
                protectedRanges: [{ protectedRangeId: 9, range: { sheetId: 0, startRowIndex: 0, endRowIndex: 1 }, description: 'Header', warningOnly: false, editors: { users: ['ada@example.com'], groups: [] } }],
                charts: [{ chartId: 55, spec: { title: 'Trend', basicChart: { chartType: 'LINE' } }, position: { overlayPosition: { anchorCell: { sheetId: 0, rowIndex: 1, columnIndex: 4 } } } }],
            }],
        },
    });

    const ss = sheets.getSpreadsheet('https://docs.google.com/spreadsheets/u/0/d/ss1/edit#gid=0', {
        includeGridData: true,
        ranges: ['Deals!A1:B2'],
    });
    assert.equal(host.checks[0].capability, 'submilli/google-sheets.getSpreadsheet');
    assert.deepEqual(host.checks[0].context, { spreadsheetId: 'ss1' });
    assert.equal(ss.properties.title, 'Revenue');
    assert.equal(ss.sheets[0].properties.tabColor, '#000000', 'proto3 omitted RGB channels parse as black');
    const cell = ss.sheets[0].data[0].rowData[0].values[0];
    assert.equal(cell.userEnteredValue.formulaValue, '=SUM(B2:B5)');
    assert.equal(cell.effectiveValue.numberValue, 42);
    assert.equal(cell.userEnteredFormat.backgroundColor, '#ff0000');
    assert.equal(cell.userEnteredFormat.borders.top.color, '#0000ff');
    assert.equal(cell.userEnteredFormat.textFormat.foregroundColor, '#000000');
    assert.equal(cell.userEnteredFormat.textFormat.linkUri, 'https://example.com');
    assert.equal(ss.sheets[0].charts[0].chartType, 'LINE');
    assert.equal(ss.sheets[0].charts[0].anchorColumnIndex, 4);
    assert.equal(ss.sheets[0].protectedRanges[0].editorUsers[0], 'ada@example.com');
    assert.equal(ss.sheets[0].filterViews[0].criteria['1'].hiddenValues[0], 'Closed');

    // 404 returns null
    assert.equal(sheets.getSpreadsheet('missing-id'), null);
});

test('values API endpoints encode query parameters, repeatable ranges, PUT/POST methods, and parse results', () => {
    reset();
    on('GET', 'spreadsheets/ss1/values/Deals!A1%3AC3?valueRenderOption=UNFORMATTED_VALUE&dateTimeRenderOption=SERIAL_NUMBER&majorDimension=ROWS', {
        status: 200,
        data: { range: 'Deals!A1:C3', majorDimension: 'ROWS', values: [['A', 1, true]] },
    });
    const vr = sheets.getValues('ss1', 'Deals!A1:C3', {
        valueRenderOption: 'UNFORMATTED_VALUE',
        dateTimeRenderOption: 'SERIAL_NUMBER',
        majorDimension: 'ROWS',
    });
    assert.deepEqual(vr.values, [['A', 1, true]]);

    on('GET', 'spreadsheets/ss1/values:batchGet?ranges=Deals!A1%3AB2&ranges=Summary!A1&valueRenderOption=FORMULA', {
        status: 200,
        data: {
            valueRanges: [
                { range: 'Deals!A1:B2', majorDimension: 'ROWS', values: [['=1+1']] },
                { range: 'Summary!A1', majorDimension: 'ROWS', values: [[2]] },
            ],
        },
    });
    const multi = sheets.batchGetValues('ss1', ['Deals!A1:B2', 'Summary!A1'], { valueRenderOption: 'FORMULA' });
    assert.equal(multi.length, 2);
    assert.equal(multi[0].values[0][0], '=1+1');

    on('PUT', 'spreadsheets/ss1/values/Deals!A1%3AB1?valueInputOption=USER_ENTERED&includeValuesInResponse=true&responseValueRenderOption=FORMATTED_VALUE', {
        status: 200,
        data: {
            spreadsheetId: 'ss1',
            updatedRange: 'Deals!A1:B1',
            updatedRows: 1,
            updatedColumns: 2,
            updatedCells: 2,
            updatedData: { range: 'Deals!A1:B1', majorDimension: 'ROWS', values: [['X', '10']] },
        },
    });
    const upd = sheets.updateValues('ss1', 'Deals!A1:B1', [['X', 10]], {
        includeValuesInResponse: true,
        responseValueRenderOption: 'FORMATTED_VALUE',
    });
    assert.equal(upd.updatedCells, 2);
    assert.equal(upd.updatedData.values[0][1], '10');

    on('POST', 'spreadsheets/ss1/values:batchUpdate', {
        status: 200,
        data: {
            spreadsheetId: 'ss1',
            totalUpdatedRows: 2,
            totalUpdatedColumns: 2,
            totalUpdatedCells: 4,
            totalUpdatedSheets: 1,
            responses: [{ spreadsheetId: 'ss1', updatedRange: 'Deals!A1:B2', updatedRows: 2, updatedColumns: 2, updatedCells: 4 }],
        },
    });
    const bUpd = sheets.batchUpdateValues('ss1', [{ range: 'Deals!A1:B2', values: [['a', 'b'], [1, 2]] }], { valueInputOption: 'RAW' });
    assert.equal(bUpd.totalUpdatedCells, 4);
    assert.equal(host.requests[host.requests.length - 1].body.valueInputOption, 'RAW');

    on('POST', 'spreadsheets/ss1/values/Deals!A%3AB:append?valueInputOption=USER_ENTERED&insertDataOption=INSERT_ROWS', {
        status: 200,
        data: {
            spreadsheetId: 'ss1',
            tableRange: 'Deals!A1:B2',
            updates: { spreadsheetId: 'ss1', updatedRange: 'Deals!A3:B3', updatedRows: 1, updatedColumns: 2, updatedCells: 2 },
        },
    });
    const app = sheets.appendValues('ss1', 'Deals!A:B', [['c', 3]]);
    assert.equal(app.tableRange, 'Deals!A1:B2');
    assert.equal(app.updates.updatedRange, 'Deals!A3:B3');

    on('POST', 'spreadsheets/ss1/values/Deals!A2%3AB5:clear', {
        status: 200,
        data: { spreadsheetId: 'ss1', clearedRange: 'Deals!A2:B5' },
    });
    assert.equal(sheets.clearValues('ss1', 'Deals!A2:B5').clearedRange, 'Deals!A2:B5');

    on('POST', 'spreadsheets/ss1/values:batchClear', {
        status: 200,
        data: { spreadsheetId: 'ss1', clearedRanges: ['Deals!A2:B5', 'Summary!A1:A10'] },
    });
    assert.deepEqual(sheets.batchClearValues('ss1', ['Deals!A2:B5', 'Summary!A1:A10']).clearedRanges, ['Deals!A2:B5', 'Summary!A1:A10']);
});

test('createSpreadsheet with initial sheets creates tabs, populates values, styles headers, and auto-resizes columns', () => {
    reset();
    on('POST', 'spreadsheets', {
        status: 200,
        data: {
            spreadsheetId: 'new-ss',
            spreadsheetUrl: 'https://docs.google.com/spreadsheets/d/new-ss/edit',
            properties: { title: 'Q4', locale: 'en_US', autoRecalc: 'ON_CHANGE', timeZone: 'UTC' },
            sheets: [
                { properties: { sheetId: 10, title: 'Q4 Deals', index: 0, sheetType: 'GRID', gridProperties: { rowCount: 1000, columnCount: 26, frozenRowCount: 1, frozenColumnCount: 0, hideGridlines: false } } },
                { properties: { sheetId: 20, title: 'Raw Log', index: 1, sheetType: 'GRID' } },
            ],
        },
    });
    on('POST', 'spreadsheets/new-ss/values:batchUpdate', {
        status: 200,
        data: { spreadsheetId: 'new-ss', totalUpdatedRows: 2, totalUpdatedColumns: 2, totalUpdatedCells: 4, totalUpdatedSheets: 1, responses: [] },
    });
    on('POST', 'spreadsheets/new-ss:batchUpdate', (req) => ({
        status: 200,
        data: { spreadsheetId: 'new-ss', replies: req.body.requests.map(() => ({})) },
    }));

    const created = sheets.createSpreadsheet('Q4', {
        locale: 'en_US',
        timeZone: 'UTC',
        sheets: [
            {
                title: 'Q4 Deals',
                headers: ['001', 'Amount'],
                rows: [['Acme', '=100+20']],
                headerBackground: '#e8f0fe',
                autoResizeColumns: true,
                tabColor: '#1a73e8',
            },
            {
                title: 'Raw Log',
                rows: [['=NOT_A_FORMULA']],
                valueInputOption: 'RAW',
            },
        ],
    });
    assert.equal(created.spreadsheetId, 'new-ss');
    // 1 POST spreadsheets + 1 RAW values:batchUpdate (headers + Raw Log) + 1 USER_ENTERED values:batchUpdate (Q4 Deals rows) + 1 spreadsheets:batchUpdate
    assert.equal(host.requests.length, 4);
    assert.equal(host.requests[0].body.sheets[0].properties.gridProperties.frozenRowCount, 1);
    assert.equal(host.requests[1].body.valueInputOption, 'RAW');
    assert.equal(host.requests[1].body.data[0].range, "'Q4 Deals'!A1:B1");
    assert.deepEqual(host.requests[1].body.data[0].values, [['001', 'Amount']]);
    assert.equal(host.requests[1].body.data[1].range, "'Raw Log'!A1");
    assert.equal(host.requests[2].body.valueInputOption, 'USER_ENTERED');
    assert.equal(host.requests[2].body.data[0].range, "'Q4 Deals'!A2:B2");
    const styleReqs = host.requests[3].body.requests;
    assert.equal(styleReqs.length, 2);
    assert.equal(styleReqs[0].repeatCell.fields, 'userEnteredFormat.backgroundColorStyle,userEnteredFormat.textFormat.bold');
    assert.equal(styleReqs[1].autoResizeDimensions.dimensions.sheetId, 10);

    // Wide initial sheet (> 26 columns) pre-sizes gridProperties.columnCount on POST spreadsheets.
    reset();
    on('POST', 'spreadsheets', {
        status: 200,
        data: {
            spreadsheetId: 'wide-ss',
            spreadsheetUrl: 'https://docs.google.com/spreadsheets/d/wide-ss/edit',
            properties: { title: 'Wide', locale: 'en_US', autoRecalc: 'ON_CHANGE', timeZone: 'UTC' },
            sheets: [{ properties: { sheetId: 0, title: '2026_Data', index: 0, sheetType: 'GRID', gridProperties: { rowCount: 1000, columnCount: 30, frozenRowCount: 1, frozenColumnCount: 0, hideGridlines: false } } }],
        },
    });
    on('POST', 'spreadsheets/wide-ss/values:batchUpdate', { status: 200, data: { spreadsheetId: 'wide-ss', responses: [] } });
    on('POST', 'spreadsheets/wide-ss:batchUpdate', { status: 200, data: { spreadsheetId: 'wide-ss', replies: [{}] } });
    const wideHeaders = Array.from({ length: 30 }, (_, idx) => 'C' + idx);
    sheets.createSpreadsheet('Wide', { sheets: [{ title: '2026_Data', headers: wideHeaders }] });
    assert.equal(host.requests[0].body.sheets[0].properties.gridProperties.columnCount, 30);
    assert.equal(host.requests[1].body.data[0].range, "'2026_Data'!A1:AD1");
});

test('batchUpdate encodes all SheetUpdate variants with automatic field masks, null clearing, and typed replies', () => {
    reset();
    const updates = [
        { kind: 'updateSpreadsheetProperties', properties: { title: 'Renamed', timeZone: 'UTC' } },
        { kind: 'addSheet', title: 'Tab2', frozenRowCount: 1, tabColor: '#34a853' },
        { kind: 'deleteSheet', sheetId: 99 },
        { kind: 'duplicateSheet', sourceSheetId: 0, newSheetName: 'Copy' },
        { kind: 'updateSheetProperties', sheetId: 0, properties: { title: 'Main', tabColor: null, frozenRowCount: 2, hideGridlines: true } },
        {
            kind: 'repeatCell',
            range: { sheetId: 0, startRowIndex: 0, endRowIndex: 1, startColumnIndex: 0, endColumnIndex: 3 },
            cell: {
                format: {
                    backgroundColor: null,
                    padding: { top: 4 },
                    horizontalAlignment: 'CENTER',
                    numberFormat: { type: 'CURRENCY', pattern: '$#,##0' },
                    textFormat: { bold: true, foregroundColor: '#fff', linkUri: null },
                },
                note: null,
            },
        },
        { kind: 'updateCells', start: { sheetId: 0, rowIndex: 1, columnIndex: 0 }, rows: [[{ value: 'Acme', note: 'a' }, { formula: '=1+2', note: 'calc' }]] },
        { kind: 'appendCells', sheetId: 0, rows: [[{ value: 42, format: { wrapStrategy: 'WRAP' } }]] },
        { kind: 'updateBorders', range: { sheetId: 0, startRowIndex: 0, endRowIndex: 2 }, top: { style: 'SOLID', color: '#000' }, bottom: { style: 'NONE' } },
        { kind: 'mergeCells', range: { sheetId: 0, startRowIndex: 0, endRowIndex: 1, startColumnIndex: 0, endColumnIndex: 2 } },
        { kind: 'unmergeCells', range: { sheetId: 0, startRowIndex: 0, endRowIndex: 1, startColumnIndex: 0, endColumnIndex: 2 } },
        { kind: 'copyPaste', source: { sheetId: 0, startRowIndex: 0, endRowIndex: 1 }, destination: { sheetId: 0, startRowIndex: 5, endRowIndex: 6 }, pasteType: 'PASTE_VALUES', pasteOrientation: 'TRANSPOSE' },
        { kind: 'cutPaste', source: { sheetId: 0, startRowIndex: 2, endRowIndex: 3 }, destination: { sheetId: 0, rowIndex: 6, columnIndex: 0 } },
        { kind: 'autoFill', sourceAndDestination: { source: { sheetId: 0, startRowIndex: 1, endRowIndex: 2, startColumnIndex: 0, endColumnIndex: 1 }, dimension: 'ROWS', fillLength: 5 } },
        { kind: 'pasteData', coordinate: { sheetId: 0, rowIndex: 10, columnIndex: 0 }, data: 'a,b\n1,2', delimiter: ',' },
        { kind: 'findReplace', find: 'old', replacement: 'new', matchCase: true },
        { kind: 'insertDimension', range: { sheetId: 0, dimension: 'ROWS', startIndex: 1, endIndex: 3 }, inheritFromBefore: true },
        { kind: 'deleteDimension', range: { sheetId: 0, dimension: 'COLUMNS', startIndex: 4, endIndex: 5 } },
        { kind: 'appendDimension', sheetId: 0, dimension: 'ROWS', length: 10 },
        { kind: 'moveDimension', source: { sheetId: 0, dimension: 'ROWS', startIndex: 2, endIndex: 3 }, destinationIndex: 5 },
        { kind: 'updateDimensionProperties', range: { sheetId: 0, dimension: 'COLUMNS', startIndex: 0, endIndex: 2 }, properties: { pixelSize: 180, hiddenByUser: false } },
        { kind: 'autoResizeDimensions', dimensions: { sheetId: 0, dimension: 'COLUMNS', startIndex: 0, endIndex: 3 } },
        { kind: 'insertRange', range: { sheetId: 0, startRowIndex: 1, endRowIndex: 2, startColumnIndex: 0, endColumnIndex: 2 }, shiftDimension: 'ROWS' },
        { kind: 'deleteRange', range: { sheetId: 0, startRowIndex: 1, endRowIndex: 2, startColumnIndex: 0, endColumnIndex: 2 }, shiftDimension: 'ROWS' },
        { kind: 'sortRange', range: { sheetId: 0, startRowIndex: 1, endRowIndex: 10 }, sortSpecs: [{ dimensionIndex: 2, sortOrder: 'DESCENDING' }] },
        { kind: 'setBasicFilter', filter: { range: { sheetId: 0, startRowIndex: 0, endRowIndex: 10 } } },
        { kind: 'clearBasicFilter', sheetId: 0 },
        { kind: 'addFilterView', title: 'High Value', range: { sheetId: 0, startRowIndex: 0, endRowIndex: 10 } },
        { kind: 'deleteFilterView', filterId: 7 },
        { kind: 'setDataValidation', range: { sheetId: 0, startRowIndex: 1, endRowIndex: 10, startColumnIndex: 1, endColumnIndex: 2 }, rule: null },
        { kind: 'trimWhitespace', range: { sheetId: 0, startRowIndex: 0, endRowIndex: 10 } },
        { kind: 'deleteDuplicates', range: { sheetId: 0, startRowIndex: 1, endRowIndex: 10 } },
        { kind: 'textToColumns', source: { sheetId: 0, startRowIndex: 1, endRowIndex: 10, startColumnIndex: 0, endColumnIndex: 1 }, delimiterType: 'COMMA' },
        { kind: 'addNamedRange', name: 'KPI', range: { sheetId: 0, startRowIndex: 0, endRowIndex: 2 } },
        { kind: 'updateNamedRange', namedRangeId: 'nr1', name: 'KPI2' },
        { kind: 'deleteNamedRange', namedRangeId: 'nr1' },
        { kind: 'addConditionalFormatRule', ranges: [{ sheetId: 0, startRowIndex: 1, endRowIndex: 10 }], condition: { type: 'NUMBER_GREATER', values: [{ userEnteredValue: '100' }] }, format: { backgroundColor: '#e6f4ea' } },
        { kind: 'updateConditionalFormatRule', sheetId: 0, index: 0, newIndex: 1 },
        { kind: 'deleteConditionalFormatRule', sheetId: 0, index: 0 },
        { kind: 'addProtectedRange', range: { sheetId: 0, startRowIndex: 0, endRowIndex: 1 }, description: 'Lock header', editorUsers: ['ada@example.com'] },
        { kind: 'updateProtectedRange', protectedRangeId: 9, warningOnly: true },
        { kind: 'deleteProtectedRange', protectedRangeId: 9 },
        {
            kind: 'addChart',
            spec: {
                title: 'Revenue',
                chartType: 'COLUMN',
                domainRange: { sheetId: 0, startRowIndex: 0, endRowIndex: 5, startColumnIndex: 0, endColumnIndex: 1 },
                seriesRanges: [{ sheetId: 0, startRowIndex: 0, endRowIndex: 5, startColumnIndex: 1, endColumnIndex: 2 }],
            },
            position: { sheetId: 0, rowIndex: 1, columnIndex: 4 },
        },
        {
            kind: 'updateChartSpec',
            chartId: 55,
            spec: {
                title: 'Revenue Updated',
                chartType: 'LINE',
                domainRange: { sheetId: 0, startRowIndex: 0, endRowIndex: 5, startColumnIndex: 0, endColumnIndex: 1 },
                seriesRanges: [{ sheetId: 0, startRowIndex: 0, endRowIndex: 5, startColumnIndex: 1, endColumnIndex: 2 }],
            },
        },
        { kind: 'deleteEmbeddedObject', objectId: 55 },
    ];

    on('POST', 'spreadsheets/ss1:batchUpdate', {
        status: 200,
        data: {
            spreadsheetId: 'ss1',
            replies: updates.map((u) => {
                if (u.kind === 'addSheet') return { addSheet: { properties: { sheetId: 2, title: 'Tab2', index: 1 } } };
                if (u.kind === 'duplicateSheet') return { duplicateSheet: { properties: { sheetId: 3, title: 'Copy', index: 2 } } };
                if (u.kind === 'findReplace') return { findReplace: { valuesChanged: 2, formulasChanged: 0, rowsChanged: 2, sheetsChanged: 1, occurrencesChanged: 2 } };
                if (u.kind === 'trimWhitespace') return { trimWhitespace: { cellsChangedCount: 4 } };
                if (u.kind === 'deleteDuplicates') return { deleteDuplicates: { duplicatesRemovedCount: 1 } };
                if (u.kind === 'addNamedRange') return { addNamedRange: { namedRange: { namedRangeId: 'nr2', name: 'KPI', range: { sheetId: 0 } } } };
                if (u.kind === 'addFilterView') return { addFilterView: { filter: { filterViewId: 12, title: 'High Value', range: { sheetId: 0 } } } };
                if (u.kind === 'addProtectedRange') return { addProtectedRange: { protectedRange: { protectedRangeId: 19, range: { sheetId: 0 }, warningOnly: false } } };
                if (u.kind === 'addChart') return { addChart: { chart: { chartId: 77, spec: { title: 'Revenue', basicChart: { chartType: 'COLUMN' } } } } };
                return {};
            }),
        },
    });

    const res = sheets.batchUpdate('ss1', updates);
    assert.equal(res.replies.length, updates.length);
    const reqs = host.requests[0].body.requests;
    assert.equal(reqs.length, updates.length);
    assert.equal(reqs[0].updateSpreadsheetProperties.fields, 'title,timeZone');
    assert.equal(reqs[4].updateSheetProperties.fields, 'title,tabColorStyle,gridProperties.frozenRowCount,gridProperties.hideGridlines');
    assert.equal(reqs[4].updateSheetProperties.properties.tabColorStyle, undefined, 'null tabColor omits value so field mask clears it');
    assert.equal(
        reqs[5].repeatCell.fields,
        'userEnteredFormat.numberFormat,userEnteredFormat.backgroundColorStyle,userEnteredFormat.padding.top,userEnteredFormat.horizontalAlignment,userEnteredFormat.textFormat.foregroundColorStyle,userEnteredFormat.textFormat.bold,userEnteredFormat.textFormat.link,note',
    );
    assert.equal(reqs[6].updateCells.fields, 'userEnteredValue,note');
    assert.equal(reqs[15].findReplace.allSheets, true);
    assert.equal(reqs[20].updateDimensionProperties.fields, 'pixelSize,hiddenByUser');
    assert.equal(reqs[29].setDataValidation.rule, undefined, 'null rule clears validation');
    assert.equal(reqs[34].updateNamedRange.fields, 'name');
    assert.equal(reqs[37].updateConditionalFormatRule.sheetId, 0, 'move instruction sends sheetId');
    assert.equal(reqs[40].updateProtectedRange.fields, 'warningOnly');

    assert.equal(res.replies[1].kind, 'addSheet');
    assert.equal(res.replies[1].properties.sheetId, 2);
    assert.equal(res.replies[15].kind, 'findReplace');
    assert.equal(res.replies[15].occurrencesChanged, 2);
    assert.equal(res.replies[30].kind, 'trimWhitespace');
    assert.equal(res.replies[30].cellsChangedCount, 4);
    assert.equal(res.replies[31].kind, 'deleteDuplicates');
    assert.equal(res.replies[31].duplicatesRemovedCount, 1);
    assert.equal(res.replies[42].kind, 'addChart');
    assert.equal(res.replies[42].chart.chartId, 77);
});

test('error decoding (Google, OAuth, malformed) and denied capability checks send zero HTTP requests', () => {
    reset();
    on('GET', 'spreadsheets/err1', {
        status: 403,
        body: '\n  {"error":{"status":"PERMISSION_DENIED","message":"Denied","errors":[{"reason":""}]}}',
    });
    assert.throws(() => sheets.getSpreadsheet('err1'), (e) => e.code === 'PERMISSION_DENIED' && e.status === 403);

    on('GET', 'spreadsheets/err-reason', {
        status: 429,
        body: '{"error":{"status":"RESOURCE_EXHAUSTED","message":"Quota","errors":[{"reason":"rateLimitExceeded"}]}}',
    });
    assert.throws(() => sheets.getSpreadsheet('err-reason'), (e) => e.code === 'rateLimitExceeded' && e.status === 429);

    on('GET', 'spreadsheets/err-oauth', {
        status: 401,
        body: '{"error":"invalid_grant","error_description":"Token expired"}',
    });
    assert.throws(() => sheets.getSpreadsheet('err-oauth'), (e) => e.code === 'invalid_grant' && e.message === 'Token expired' && e.status === 401);

    on('GET', 'spreadsheets/err-null-detail', {
        status: 400,
        body: '{"error":{"status":"INVALID_ARGUMENT","message":"Bad range","errors":[null]}}',
    });
    assert.throws(() => sheets.getSpreadsheet('err-null-detail'), (e) => e.code === 'INVALID_ARGUMENT' && e.message === 'Bad range');

    on('GET', 'spreadsheets/err2', { status: 502, body: '<html>Bad Gateway</html>' });
    assert.throws(() => sheets.getSpreadsheet('err2'), (e) => e.code === 'http_error' && e.status === 502);

    on('GET', 'spreadsheets/err3', { status: 200, body: 'not-json' });
    assert.throws(() => sheets.getSpreadsheet('err3'), (e) => e.code === 'invalid_response' && e.status === 200);

    // Defensive parser tests: STYLE_UNSPECIFIED border omitted, filterSpecs fallback, null nested objects omitted, pieChart.
    on('GET', 'spreadsheets/defensive', {
        status: 200,
        data: {
            spreadsheetId: 'defensive',
            spreadsheetUrl: 'https://docs.google.com/spreadsheets/d/defensive/edit',
            properties: { title: 'Def' },
            sheets: [{
                properties: { sheetId: 0, title: 'S1', index: 0 },
                basicFilter: { range: { sheetId: 0 }, filterSpecs: [{ columnIndex: 2, filterCriteria: { hiddenValues: ['x'] } }] },
                data: [{
                    rowData: [{
                        values: [{
                            userEnteredValue: null,
                            effectiveValue: { errorValue: { type: 'DIVIDE_BY_ZERO', message: '#DIV/0!' } },
                            userEnteredFormat: {
                                backgroundColorStyle: { themeColor: 'ACCENT1' },
                                backgroundColor: { red: 0, green: 1, blue: 0 },
                                borders: { top: { style: 'STYLE_UNSPECIFIED' } },
                            },
                            dataValidation: { condition: { type: 'FUTURE_UNKNOWN_TYPE' } },
                        }],
                    }],
                }],
                charts: [{ chartId: 8, spec: { title: 'Pie', pieChart: {} } }],
            }],
        },
    });
    const defDoc = sheets.getSpreadsheet('defensive');
    const defCell = defDoc.sheets[0].data[0].rowData[0].values[0];
    assert.equal(defCell.userEnteredValue, undefined, 'explicit null nested object stays undefined');
    assert.equal(defCell.effectiveValue.errorValue.type, 'DIVIDE_BY_ZERO');
    assert.equal(defCell.userEnteredFormat.backgroundColor, '#00ff00', 'falls back to legacy color when themeColor used');
    assert.equal(defCell.userEnteredFormat.borders.top, undefined, 'STYLE_UNSPECIFIED border omitted cleanly');
    assert.equal(defCell.dataValidation.condition.type, 'CUSTOM_FORMULA', 'unknown condition type falls back safely');
    assert.equal(defDoc.sheets[0].basicFilter.criteria['2'].hiddenValues[0], 'x', 'filterSpecs fallback works');
    assert.equal(defDoc.sheets[0].charts[0].chartType, 'PIE');

    // textToColumns infers CUSTOM when delimiter is given without delimiterType, findReplace allows
    // allSheets: false with sheetId, updateConditionalFormatRule rule-replacement omits sheetId,
    // appendCells unions heterogeneous cell masks, updateSpreadsheetProperties trims locale/timeZone,
    // and pasteData with html: true omits delimiter.
    on('POST', 'spreadsheets/ss1:batchUpdate', { status: 200, data: { spreadsheetId: 'ss1', replies: [{}, {}, {}, {}, {}, {}] } });
    sheets.batchUpdate('ss1', [
        { kind: 'textToColumns', source: { sheetId: 0, startColumnIndex: 0, endColumnIndex: 1 }, delimiter: '|' },
        { kind: 'findReplace', find: 'a', replacement: 'b', sheetId: 0, allSheets: false },
        {
            kind: 'updateConditionalFormatRule',
            sheetId: 0,
            index: 1,
            rule: { ranges: [{ sheetId: 0, startRowIndex: 1, endRowIndex: 5 }], condition: { type: 'NOT_BLANK' }, format: { backgroundColor: '#e6f4ea' } },
        },
        { kind: 'appendCells', sheetId: 0, rows: [[{ value: 'a' }, { value: 2, note: 'n' }]] },
        { kind: 'updateSpreadsheetProperties', properties: { locale: ' en_US ', timeZone: ' UTC ' } },
        { kind: 'pasteData', coordinate: { sheetId: 0, rowIndex: 0, columnIndex: 0 }, data: '<b>a</b>', html: true },
    ]);
    const lastReqs = host.requests[host.requests.length - 1].body.requests;
    assert.equal(lastReqs[0].textToColumns.delimiterType, 'CUSTOM');
    assert.equal(lastReqs[0].textToColumns.delimiter, '|');
    assert.equal(lastReqs[1].findReplace.sheetId, 0);
    assert.equal(lastReqs[1].findReplace.allSheets, undefined);
    assert.equal(lastReqs[2].updateConditionalFormatRule.sheetId, undefined, 'rule replacement omits sheetId');
    assert.equal(lastReqs[2].updateConditionalFormatRule.rule.booleanRule.condition.type, 'NOT_BLANK');
    assert.equal(lastReqs[3].appendCells.fields, 'userEnteredValue,note');
    assert.equal(lastReqs[4].updateSpreadsheetProperties.properties.locale, 'en_US');
    assert.equal(lastReqs[4].updateSpreadsheetProperties.properties.timeZone, 'UTC');
    assert.equal(lastReqs[5].pasteData.html, true);
    assert.equal(lastReqs[5].pasteData.delimiter, undefined);

    reset();
    host.denial((cap) => cap === 'submilli/google-sheets.batchUpdate');
    assert.throws(() => sheets.batchUpdate('ss1', [{ kind: 'addSheet', title: 'X' }]), /Capability denied/);
    assert.equal(host.requests.length, 0);
});

test('getSpreadsheet includeComments parses comments, cell anchors, and resolves A1 via getCommentLocation', () => {
    reset();
    on('GET', 'spreadsheets/ss1?commentsViewMode=COMMENTS_VIEW_MODE_INCLUDED', {
        status: 200,
        data: {
            spreadsheetId: 'ss1',
            spreadsheetUrl: 'https://docs.google.com/spreadsheets/d/ss1/edit',
            properties: { title: 'Forecast', locale: 'en_US', autoRecalc: 'ON_CHANGE', timeZone: 'UTC' },
            commentsViewMode: 'COMMENTS_VIEW_MODE_INCLUDED',
            sheets: [
                {
                    properties: { sheetId: 42, title: "Q4's Plan", index: 0, sheetType: 'GRID' },
                    commentAnchors: [
                        null,
                        { anchorId: '', range: { startRowIndex: 0, endRowIndex: 1 } },
                        { anchorId: 'anc-no-range' },
                        { anchorId: 'anc-bad-range', range: 'A1' },
                        {
                            anchorId: 'anc-cell',
                            range: { startRowIndex: 1, endRowIndex: 2, startColumnIndex: 2, endColumnIndex: 3 },
                        },
                        {
                            anchorId: 'anc-empty',
                            range: {},
                        },
                    ],
                },
            ],
            comments: [
                {
                    commentId: 'c-1',
                    anchorId: 'anc-cell',
                    plainTextQuote: '42000',
                    status: 'OPEN',
                    headPost: {
                        postId: 'p-1',
                        content: 'Double-check formula',
                        contentHtml: 'Double-check formula',
                        author: { displayName: 'Dana', user: 'users/42', anonymous: false, me: true },
                        createTime: '2026-12-01T00:00:00Z',
                        updateTime: '2026-12-01T00:00:00Z',
                    },
                    replies: [
                        null,
                        'malformed',
                        {
                            postId: 'p-2',
                            content: 'Verified',
                            contentHtml: 'Verified',
                            commentAction: 'RESOLVE',
                            author: { displayName: 'Eli', anonymous: false, me: false },
                            createTime: '2026-12-01T01:00:00Z',
                            updateTime: '2026-12-01T01:00:00Z',
                        },
                    ],
                },
            ],
        },
    });
    const doc = sheets.getSpreadsheet('ss1', { includeComments: true });
    assert.equal(host.requests.length, 1);
    const params = new URL(host.requests[0].url).searchParams;
    assert.equal(params.get('commentsViewMode'), 'COMMENTS_VIEW_MODE_INCLUDED');
    assert.equal(doc.commentsViewMode, 'COMMENTS_VIEW_MODE_INCLUDED');
    assert.equal(doc.comments.length, 1);
    assert.equal(doc.comments[0].plainTextQuote, '42000');
    assert.equal(doc.comments[0].replies.length, 1);
    assert.equal(doc.comments[0].replies[0].commentAction, 'RESOLVE');
    assert.equal(doc.sheets[0].commentAnchors.length, 2, 'skips empty anchorId and missing/non-object range entries');
    assert.equal(doc.sheets[0].commentAnchors[0].range.sheetId, 42, 'falls back to parent sheetId when omitted');
    const nanAnchorDoc = sheets.parseSpreadsheet({
        sheets: [{ properties: { sheetId: 42 }, commentAnchors: [{ anchorId: 'a', range: { sheetId: Number.NaN } }] }],
    });
    assert.equal(nanAnchorDoc.sheets[0].commentAnchors[0].range.sheetId, 42, 'falls back to parent sheetId when non-finite');

    const expectedLoc = {
        anchorId: 'anc-cell',
        sheetId: 42,
        sheetTitle: "Q4's Plan",
        range: { sheetId: 42, startRowIndex: 1, endRowIndex: 2, startColumnIndex: 2, endColumnIndex: 3 },
        a1: "'Q4''s Plan'!C2",
    };
    assert.deepEqual(doc.comments[0].location, expectedLoc, 'comment.location is pre-populated on getSpreadsheet');
    const loc = sheets.getCommentLocation(doc, doc.comments[0]);
    assert.deepEqual(loc, expectedLoc);
    const wholeSheetLoc = sheets.getCommentLocation(doc, 'anc-empty');
    assert.equal(wholeSheetLoc.a1, "'Q4''s Plan'");

    // Mutating comment.location.range must not alias sheet.commentAnchors[0].range
    doc.comments[0].location.range.endRowIndex = 99;
    assert.equal(doc.sheets[0].commentAnchors[0].range.endRowIndex, 2);

    // Unanchored, dangling anchorId, and malformed-bounds anchor edge cases
    const edgeDoc = sheets.parseSpreadsheet({
        sheets: [
            {
                properties: { sheetId: 42, title: 'Deals' },
                commentAnchors: [
                    { anchorId: 'anc-bad-bounds', range: { startRowIndex: 5, endRowIndex: 2, startColumnIndex: 0, endColumnIndex: 1 } },
                ],
            },
        ],
        comments: [
            {
                commentId: 'c-unanchored',
                anchorId: '',
                plainTextQuote: '',
                status: 'OPEN',
                headPost: { postId: 'p-u', content: 'Drive comment', contentHtml: 'Drive comment', author: { displayName: 'A' } },
                replies: [],
            },
            {
                commentId: 'c-dangling',
                anchorId: 'anc-missing',
                plainTextQuote: '',
                status: 'OPEN',
                headPost: { postId: 'p-d', content: 'Dangling', contentHtml: 'Dangling', author: { displayName: 'A' } },
                replies: [],
            },
            {
                commentId: 'c-bad-bounds',
                anchorId: 'anc-bad-bounds',
                plainTextQuote: '',
                status: 'OPEN',
                headPost: { postId: 'p-b', content: 'Bad bounds', contentHtml: 'Bad bounds', author: { displayName: 'A' } },
                replies: [],
            },
        ],
    });
    assert.equal(edgeDoc.comments[0].location, undefined);
    assert.equal(edgeDoc.comments[1].location, undefined);
    assert.equal(edgeDoc.comments[2].location.a1, '');
    assert.equal(edgeDoc.comments[2].location.sheetId, 42);

    // Duplicate anchorId across sheets keeps first-match precedence (matching getCommentLocation)
    const dupDoc = sheets.parseSpreadsheet({
        sheets: [
            {
                properties: { sheetId: 1, title: 'First' },
                commentAnchors: [
                    { anchorId: 'anc-dup', range: { startRowIndex: 0, endRowIndex: 1, startColumnIndex: 0, endColumnIndex: 1 } },
                ],
            },
            {
                properties: { sheetId: 2, title: 'Second' },
                commentAnchors: [
                    { anchorId: 'anc-dup', range: { startRowIndex: 4, endRowIndex: 5, startColumnIndex: 3, endColumnIndex: 4 } },
                ],
            },
        ],
        comments: [
            {
                commentId: 'c-dup',
                anchorId: 'anc-dup',
                plainTextQuote: 'x',
                status: 'OPEN',
                headPost: { postId: 'p-dup', content: 'Dup', contentHtml: 'Dup', author: { displayName: 'A' } },
                replies: [],
            },
        ],
    });
    assert.equal(dupDoc.comments[0].location.sheetId, 1);
    assert.equal(dupDoc.comments[0].location.a1, 'First!A1');
    assert.deepEqual(dupDoc.comments[0].location, sheets.getCommentLocation(dupDoc, 'anc-dup'));
});

test('addComment, replyToComment, and batchUpdate comment mutations encode and parse accurately', () => {
    reset();
    on('POST', 'spreadsheets/ss1:batchUpdate', {
        status: 200,
        data: {
            spreadsheetId: 'ss1',
            commentUpdateState: 'ALL_SAVED',
            replies: [
                {
                    insertComment: {
                        commentThread: {
                            commentId: 'c-new',
                            anchorId: 'anc-new',
                            plainTextQuote: '18500',
                            status: 'OPEN',
                            headPost: {
                                postId: 'p-new',
                                content: 'Confirm deal close',
                                contentHtml: 'Confirm deal close',
                                author: { displayName: 'Ada', me: true },
                                createTime: '2026-12-01T02:00:00Z',
                                updateTime: '2026-12-01T02:00:00Z',
                            },
                            replies: [],
                        },
                    },
                },
            ],
        },
    });
    const thread = sheets.addComment(
        'https://docs.google.com/spreadsheets/d/ss1/edit#gid=0',
        { sheetId: 0, rowIndex: 2, columnIndex: 2 },
        'Confirm deal close',
        { assigneeEmailAddress: 'owner@example.com' },
    );
    assert.equal(thread.commentId, 'c-new');
    assert.equal(thread.anchorId, 'anc-new');
    assert.equal(thread.plainTextQuote, '18500');
    assert.deepEqual(host.checks[0], { capability: 'submilli/google-sheets.addComment', context: { spreadsheetId: 'ss1' } });
    assert.deepEqual(host.requests[0].body, {
        requests: [
            {
                insertComment: {
                    coordinate: { sheetId: 0, rowIndex: 2, columnIndex: 2 },
                    content: 'Confirm deal close',
                    assigneeEmailAddress: 'owner@example.com',
                },
            },
        ],
    });

    // Exact 2048-byte UTF-8 comment payloads (4-byte emoji and 3-byte lone surrogate) are accepted
    assert.equal(sheets.addComment('ss1', { sheetId: 0, rowIndex: 0, columnIndex: 0 }, '🚀'.repeat(512)).commentId, 'c-new');
    assert.equal(sheets.addComment('ss1', { sheetId: 0, rowIndex: 0, columnIndex: 0 }, 'a'.repeat(2045) + '\ud800').commentId, 'c-new');

    // replyToComment
    reset();
    on('POST', 'spreadsheets/ss1:batchUpdate', {
        status: 200,
        data: {
            spreadsheetId: 'ss1',
            commentUpdateState: 'ALL_SAVED',
            replies: [
                {
                    addCommentReply: {
                        post: {
                            postId: 'p-rep',
                            content: 'Done',
                            contentHtml: 'Done',
                            commentAction: 'RESOLVE',
                            author: { displayName: 'Ada', me: true },
                            createTime: '2026-12-01T02:05:00Z',
                            updateTime: '2026-12-01T02:05:00Z',
                        },
                    },
                },
            ],
        },
    });
    const post = sheets.replyToComment('ss1', 'c-new', { content: 'Done', commentAction: 'RESOLVE' });
    assert.equal(post.postId, 'p-rep');
    assert.equal(post.commentAction, 'RESOLVE');
    assert.deepEqual(host.checks[0], { capability: 'submilli/google-sheets.replyToComment', context: { spreadsheetId: 'ss1' } });
    assert.deepEqual(host.requests[0].body, {
        requests: [
            {
                addCommentReply: {
                    commentId: 'c-new',
                    post: { content: 'Done', commentAction: 'RESOLVE' },
                },
            },
        ],
    });

    // ALL_FAILED_UNKNOWN_REASON surfaces SheetsError('comment_failed')
    reset();
    on('POST', 'spreadsheets/ss1:batchUpdate', {
        status: 200,
        data: { spreadsheetId: 'ss1', commentUpdateState: 'ALL_FAILED_UNKNOWN_REASON', replies: [{}] },
    });
    assert.throws(
        () => sheets.addComment('ss1', { sheetId: 0, rowIndex: 0, columnIndex: 0 }, 'Fail me'),
        (e) => e instanceof sheets.SheetsError && e.code === 'comment_failed',
    );

    // Missing/malformed or ID-less insertComment/addCommentReply replies throw invalid_response
    reset();
    on('POST', 'spreadsheets/ss1:batchUpdate', {
        status: 200,
        data: { spreadsheetId: 'ss1', commentUpdateState: 'ALL_SAVED', replies: [{ insertComment: { commentThread: {} } }] },
    });
    assert.throws(
        () => sheets.addComment('ss1', { sheetId: 0, rowIndex: 0, columnIndex: 0 }, 'Check'),
        (e) => e instanceof sheets.SheetsError && e.code === 'invalid_response',
    );
    reset();
    on('POST', 'spreadsheets/ss1:batchUpdate', {
        status: 200,
        data: {
            spreadsheetId: 'ss1',
            commentUpdateState: 'ALL_SAVED',
            replies: [{ insertComment: {}, addCommentReply: { post: { postId: 'p-leaked' } } }],
        },
    });
    assert.equal(sheets.batchUpdate('ss1', [{ kind: 'deleteComment', commentId: 'c-1' }]).replies[0].kind, 'empty');
    reset();
    on('POST', 'spreadsheets/ss1:batchUpdate', {
        status: 200,
        data: { spreadsheetId: 'ss1', commentUpdateState: 'ALL_SAVED', replies: [{ addCommentReply: {} }] },
    });
    assert.throws(
        () => sheets.replyToComment('ss1', 'c-new', { content: 'Still here' }),
        (e) => e instanceof sheets.SheetsError && e.code === 'invalid_response',
    );
    reset();
    on('POST', 'spreadsheets/ss1:batchUpdate', {
        status: 200,
        data: { spreadsheetId: 'ss1', commentUpdateState: 'ALL_SAVED', replies: [{ addCommentReply: { post: {} } }] },
    });
    assert.throws(
        () => sheets.replyToComment('ss1', 'c-new', { content: 'Still here' }),
        (e) => e instanceof sheets.SheetsError && e.code === 'invalid_response',
    );

    // Invalid commentsViewMode on batchUpdate is rejected even when includeSpreadsheetInResponse is omitted/false
    reset();
    assert.throws(
        () => sheets.batchUpdate('ss1', [{ kind: 'deleteComment', commentId: 'c-new' }], { commentsViewMode: 'INVALID_MODE' }),
        (e) => e instanceof sheets.SheetsError && e.code === 'invalid_input',
    );
    assert.equal(host.requests.length, 0);

    // batchUpdate with updateCommentPost, deleteCommentReply, deleteComment, and commentsViewMode
    reset();
    on('POST', 'spreadsheets/ss1:batchUpdate', {
        status: 200,
        data: {
            spreadsheetId: 'ss1',
            commentUpdateState: 'ALL_SAVED',
            replies: [{}, {}, {}],
            updatedSpreadsheet: {
                spreadsheetId: 'ss1',
                spreadsheetUrl: 'https://docs.google.com/spreadsheets/d/ss1/edit',
                properties: { title: 'Forecast' },
                commentsViewMode: 'COMMENTS_VIEW_MODE_INCLUDED',
                sheets: [
                    {
                        properties: { sheetId: 7, title: 'Deals' },
                        commentAnchors: [
                            { anchorId: 'anc-7', range: { startRowIndex: 0, endRowIndex: 1, startColumnIndex: 1, endColumnIndex: 2 } },
                        ],
                    },
                ],
                comments: [
                    {
                        commentId: 'c-keep',
                        anchorId: 'anc-7',
                        plainTextQuote: 'Stage',
                        status: 'OPEN',
                        headPost: { postId: 'p-keep', content: 'Review header', contentHtml: 'Review header', author: { displayName: 'Ada' } },
                        replies: [],
                    },
                ],
            },
        },
    });
    const res = sheets.batchUpdate(
        'ss1',
        [
            { kind: 'updateCommentPost', commentId: 'c-new', postId: 'p-new', content: 'Edited' },
            { kind: 'deleteCommentReply', commentId: 'c-new', postId: 'p-rep' },
            { kind: 'deleteComment', commentId: 'c-new' },
        ],
        { includeSpreadsheetInResponse: true, commentsViewMode: 'COMMENTS_VIEW_MODE_INCLUDED' },
    );
    assert.equal(res.commentUpdateState, 'ALL_SAVED');
    assert.equal(res.updatedSpreadsheet.commentsViewMode, 'COMMENTS_VIEW_MODE_INCLUDED');
    assert.deepEqual(res.updatedSpreadsheet.comments[0].location, {
        anchorId: 'anc-7',
        sheetId: 7,
        sheetTitle: 'Deals',
        range: { sheetId: 7, startRowIndex: 0, endRowIndex: 1, startColumnIndex: 1, endColumnIndex: 2 },
        a1: 'Deals!B1',
    });
    assert.equal(host.requests[0].body.commentsViewMode, 'COMMENTS_VIEW_MODE_INCLUDED');
    assert.deepEqual(host.requests[0].body.requests, [
        { updateCommentPost: { commentId: 'c-new', postId: 'p-new', content: 'Edited' } },
        { deleteCommentReply: { commentId: 'c-new', postId: 'p-rep' } },
        { deleteComment: { commentId: 'c-new' } },
    ]);

    // Top-level updateCommentPost, deleteCommentReply, deleteComment helpers
    reset();
    on('POST', 'spreadsheets/ss1:batchUpdate', {
        status: 200,
        data: { spreadsheetId: 'ss1', commentUpdateState: 'ALL_SAVED', replies: [{}] },
    });
    sheets.updateCommentPost('https://docs.google.com/spreadsheets/d/ss1/edit#gid=0', 'c-new', 'p-new', 'Edited head post');
    assert.deepEqual(host.checks[0], { capability: 'submilli/google-sheets.updateCommentPost', context: { spreadsheetId: 'ss1' } });
    assert.deepEqual(host.requests[0].body, {
        requests: [{ updateCommentPost: { commentId: 'c-new', postId: 'p-new', content: 'Edited head post' } }],
    });

    reset();
    on('POST', 'spreadsheets/ss1:batchUpdate', {
        status: 200,
        data: { spreadsheetId: 'ss1', commentUpdateState: 'ALL_SAVED', replies: [{}] },
    });
    sheets.deleteCommentReply('ss1', 'c-new', 'p-rep');
    assert.deepEqual(host.checks[0], { capability: 'submilli/google-sheets.deleteCommentReply', context: { spreadsheetId: 'ss1' } });
    assert.deepEqual(host.requests[0].body, {
        requests: [{ deleteCommentReply: { commentId: 'c-new', postId: 'p-rep' } }],
    });

    reset();
    on('POST', 'spreadsheets/ss1:batchUpdate', {
        status: 200,
        data: { spreadsheetId: 'ss1', commentUpdateState: 'ALL_SAVED', replies: [{}] },
    });
    sheets.deleteComment('ss1', 'c-new');
    assert.deepEqual(host.checks[0], { capability: 'submilli/google-sheets.deleteComment', context: { spreadsheetId: 'ss1' } });
    assert.deepEqual(host.requests[0].body, {
        requests: [{ deleteComment: { commentId: 'c-new' } }],
    });

    // ALL_FAILED_UNKNOWN_REASON surfaces SheetsError('comment_failed') across all three helpers
    for (const invoke of [
        () => sheets.updateCommentPost('ss1', 'c-new', 'p-new', 'Edited'),
        () => sheets.deleteCommentReply('ss1', 'c-new', 'p-rep'),
        () => sheets.deleteComment('ss1', 'c-new'),
    ]) {
        reset();
        on('POST', 'spreadsheets/ss1:batchUpdate', {
            status: 200,
            data: { spreadsheetId: 'ss1', commentUpdateState: 'ALL_FAILED_UNKNOWN_REASON', replies: [{}] },
        });
        assert.throws(invoke, (e) => e instanceof sheets.SheetsError && e.code === 'comment_failed');
    }
});
