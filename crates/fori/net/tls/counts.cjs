// Stream both directions; only the client process tree is measured.
const {createSecureServer} = require('node:http2');
const {readFileSync, appendFileSync} = require('node:fs');
const {spawn} = require('node:child_process');
const server = createSecureServer({allowHTTP1: true, key: readFileSync('valid.key'), cert: readFileSync('valid.pem')});
server.on('request', (req, res) => {
    const get = req.method === 'GET';
    const service = req.url.includes('git-receive-pack') ? 'receive-pack' : 'upload-pack';
    const v2 = req.headers['git-protocol'] === 'version=2' && service === 'upload-pack';
    const peer = spawn(process.env.FORI_GIT, [service, '--stateless-rpc', ...(get ? ['--advertise-refs'] : []),
        service === 'upload-pack' ? 'source' : 'sink'], {env: {...process.env, GIT_PROTOCOL: v2 ? 'version=2' : ''}});
    let sent = 0, received = 0;
    const port = req.socket.remotePort;
    req.on('data', b => received += b.length);
    req.pipe(peer.stdin);
    res.setHeader('content-type', `application/x-git-${service}-${get ? 'advertisement' : 'result'}`);
    if (get && !v2) {
        const text = `# service=git-${service}\n`;
        const prefix = (text.length + 4).toString(16).padStart(4, '0') + text + '0000';
        sent += prefix.length;
        res.write(prefix);
    }
    peer.stderr.resume();
    peer.stdout.on('data', b => sent += b.length);
    peer.stdout.pipe(res, {end: false});
    peer.on('close', code => {
        appendFileSync('events', JSON.stringify([req.httpVersionMajor, port, req.method, received, sent, code]) + '\n');
        if (code) res.destroy(); else res.end();
    });
});
server.listen(0, '127.0.0.1', () => console.log(server.address().port));
