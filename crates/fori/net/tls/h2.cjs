// Run through remote.py --http2. Serve the test repository over negotiated h2 only.
const assert = require('node:assert/strict');
const {execFile, execFileSync} = require('node:child_process');
const {readFileSync} = require('node:fs');
const {createSecureServer} = require('node:http2');

const server = createSecureServer({key: readFileSync('valid.key'), cert: readFileSync('valid.pem')});
let sessions = 0;
const methods = [];
server.on('session', session => {
    assert.equal(session.socket.alpnProtocol, 'h2');
    sessions++;
});
server.on('stream', (stream, headers) => {
    methods.push(headers[':method']);
    const get = headers[':method'] === 'GET';
    const data = [];
    stream.on('data', part => data.push(part));
    stream.on('end', () => {
        const args = ['upload-pack', '--stateless-rpc', ...(get ? ['--advertise-refs'] : []), 'peer'];
        const body = execFileSync(process.env.FORI_GIT, args, {
            input: Buffer.concat(data), env: {...process.env, GIT_PROTOCOL: 'version=2'}, timeout: 10000,
        });
        stream.respond({'content-type': 'application/x-git-upload-pack-' + (get ? 'advertisement' : 'result')});
        stream.end(body);
    });
});
server.listen(0, '127.0.0.1', () => {
    const url = `https://127.0.0.1:${server.address().port}/peer.git`;
    execFile(process.argv[2], ['-c', 'http.version=HTTP/2', 'clone', '-q', url, 'h2-copy'], {
        timeout: 15000, env: {...process.env, GIT_TRACE_CURL: '1', GIT_TRACE_CURL_NO_DATA: '1'},
    }, (error, stdout, stderr) => {
        server.close();
        assert.equal(error, null);
        assert.match(stderr, /GET \/peer\.git\/info\/refs\?service=git-upload-pack HTTP\/2/);
        assert.equal(sessions, 1);
        assert.deepEqual(methods, ['GET', 'POST', 'POST']);
        assert.deepEqual(readFileSync('h2-copy/file'), readFileSync('peer/file'));
        console.log('ALPN h2: 1 TLS session, GET POST POST, checkout verified');
    });
});
