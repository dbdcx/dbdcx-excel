// `read_xlsx` in a browser: the extension runs on the browser test host of the SDK, each instance in a Web Worker. The test
// loads the files, which are those of the native tests (tests/workbooks.rs), and passes them as external sources.

export default ({ run, server, assert, assertEqual }) => {
    const load = async path => {
        const response = await fetch(`${server}/${path}`);
        return { path, content: new Uint8Array(await response.arrayBuffer()) };
    };
    const read = async (file, ...args) => run({ name: 'read_xlsx', arguments: [[await load(file)], ...args] });

    describe('read_xlsx', () => {
        it('reads the first sheet', async () => {
            const result = await read('orders.xlsx');
            assertEqual(result.columns, ['id', 'customer', 'price'], 'the columns are known when the query is planned');
            const rows = result.rows.map(([id, customer, price]) => [Number(id), customer, price]);
            assertEqual(rows, [[1, 'Zoë', '9.99'], [2, 'Ann & Bob', '0.5'], [3, 'Eve', null]], 'the rows');
            assertEqual(result.liveExternalSources, 0, 'the extension dropped every reader');
        });

        it('reads a range of a sheet', async () => {
            const result = await read('orders.xlsx', 'Report 2024', 'B3:C5');
            assertEqual(result.columns, ['region', '2023'], 'the columns of the range');
            const rows = result.rows.map(([region, sales]) => [region, Number(sales)]);
            assertEqual(rows, [['north', 30], ['south', 40]], 'the rows of the range');
        });

        it('takes the header as a boolean', async () => {
            const result = await read('orders.xlsx', 'Report 2024', 'B3:C5', false);
            assertEqual(result.columns, ['B', 'C'], 'the columns without a header');
            assertEqual(result.rows.length, 3, 'the first row is a row');
            const named = await read('orders.xlsx', null, null, true);
            assertEqual(named.columns, ['id', 'customer', 'price'], 'NULL is the default');
            const error = await read('orders.xlsx', null, null, 'true').then(
                () => 'no error',
                e => e.message,
            );
            assert(error.includes('header, is Utf8 and not Boolean'), error);
        });

        it('keeps the types', async () => {
            const { columns, rows } = await read('types.xlsx');
            const value = name => rows[0][columns.indexOf(name)];
            assertEqual(value('number'), '-0.5', 'a Double');
            assertEqual(value('text'), 'Zoë', 'a Varchar');
            assertEqual(value('flag'), 'true', 'a Bool');
            assertEqual(value('date'), '2020-01-01', 'a Date');
            assertEqual(value('time'), '12:00:00', 'a Time');
            assertEqual(value('timestamp'), '2020-01-01T01:02:03.500', 'a Timestamp');
            assertEqual(value('error'), null, 'an error is NULL');
        });

        it('returns every row of a large sheet once', async () => {
            const result = await read('numbers.xlsx');
            assert(result.rows.length === 100_000, `${result.rows.length} rows`);
            assert(result.rows.every(([n, name], i) => Number(n) === i && name === `the name of number ${i}`), 'the rows');
            assert(result.outputs.length > 1, 'in several outputs');
        });

        it('reads a file that needs more memory than most extensions have', async () => {
            const { rows } = await read('texts.xlsx');
            assert(rows.length === 1000 && rows.every(([text]) => text.length === 32_000), `${rows.length} rows`);
        });

        it('reads several files, also without random access', async () => {
            const file = await load('orders.xlsx');
            const files = [file, { ...file, path: 'stream.xlsx', sequential: true }];
            const { rows } = await run({ name: 'read_xlsx', arguments: [files] });
            assertEqual(rows.map(([id]) => Number(id)), [1, 2, 3, 1, 2, 3], 'the rows of both');
        });

        it('reports errors', async () => {
            const error = await read('orders.xlsx', 'Missing').then(
                () => 'no error',
                e => e.message,
            );
            assert(error.includes("no sheet 'Missing'"), error);
        });
    });
};
