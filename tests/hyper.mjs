// The functions in Hyper: SQL on the hyperdb-wasm of the SDK, which installs the extension like an application does.

export default ({ sql, files, server, assertEqual }) => {
    const load = async name => {
        const response = await fetch(`${server}/${name}`);
        const [path] = await files({ [name]: new Uint8Array(await response.arrayBuffer()) });
        return path;
    };

    describe('read_xlsx in Hyper', () => {
        it('reads the first sheet', async () => {
            const path = await load('orders.xlsx');
            const { columns, rows } = await sql(`
                SELECT id::bigint AS id, customer, price::text AS price FROM read_xlsx('${path}') ORDER BY 1`);
            assertEqual(columns, ['id', 'customer', 'price'], 'the columns');
            assertEqual(rows, [['1', 'Zoë', '9.99'], ['2', 'Ann & Bob', '0.5'], ['3', 'Eve', null]], 'the rows');
        });

        it('reads a range of a sheet', async () => {
            const path = await load('orders.xlsx');
            const { rows } = await sql(`
                SELECT region, "2023"::bigint FROM read_xlsx('${path}', 'Report 2024', 'B3:C5', true) ORDER BY 1`);
            assertEqual(rows, [['north', '30'], ['south', '40']], 'the rows of the range');
        });

        it('keeps dates, times and timestamps', async () => {
            const path = await load('types.xlsx');
            const { rows } = await sql(`
                SELECT flag, date::text, time::text, timestamp::text FROM read_xlsx('${path}') WHERE flag`);
            assertEqual(rows, [['true', '2020-01-01', '12:00:00', '2020-01-01 01:02:03.5']], 'the values');
        });

        it('reads every row of a large sheet', async () => {
            const { rows } = await sql(`SELECT count(*) FROM read_xlsx('${await load('numbers.xlsx')}')`);
            assertEqual(rows, [['100000']], 'the number of rows');
        });
    });
};
