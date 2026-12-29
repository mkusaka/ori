// Turn a truncated loopback fixture response into an HTTP/2 RST_STREAM.
const assert = require('node:assert/strict');
const http = require('node:http');
const {createSecureServer, constants} = require('node:http2');
const {readFileSync, appendFileSync} = require('node:fs');
const server = createSecureServer({key: readFileSync('valid.key'), cert: readFileSync('valid.pem')});
server.on('stream', (stream, headers) => {
    assert.equal(stream.session.socket.alpnProtocol, 'h2');
    stream.on('error', () => {});
    const reset = () => {
        if (!stream.closed) {
            appendFileSync('resets', readFileSync('case') + '\n');
            stream.close(constants.NGHTTP2_CANCEL);
        }
    };
    const data = [];
    stream.on('data', part => data.push(part));
    stream.on('end', () => {
        const body = Buffer.concat(data);
        const req = http.request({host: '127.0.0.1', port: process.argv[2], method: headers[':method'],
            path: headers[':path'], headers: {'content-length': body.length}, agent: false}, res => {
            stream.respond({'content-type': res.headers['content-type'] || 'application/octet-stream'});
            res.on('data', part => stream.write(part));
            res.on('aborted', reset);
            res.on('end', () => stream.end());
        });
        req.on('error', reset);
        req.end(body);
    });
});
server.listen(0, '127.0.0.1', () => console.log(server.address().port));
