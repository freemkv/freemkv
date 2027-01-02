"""The key-service canary (tests/media_canary.py): decision 15, with no operator-supplied probe."""

import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import struct
import sys
import tempfile
import unittest
import unittest.mock
import urllib.error

sys.path.insert(0, str(Path(__file__).parent))
import media_canary as mc  # noqa: E402

UK = bytes.fromhex('00112233445566778899aabbccddeeff')
VUK = bytes.fromhex('0f1e2d3c4b5a69788796a5b4c3d2e1f0')
S = 2048
P = 300                      # physical partition start sector
CLIP_UNITS = 40


# ── A synthetic UDF 2.50 disc image (metadata partition, FE and EFE, short and long ADs) ──

def tag(tid, loc, block):
    struct.pack_into('<HH', block, 0, tid, 3)
    struct.pack_into('<I', block, 12, loc)
    block[4] = (sum(block[0:4]) + sum(block[5:16])) & 0xFF


def file_entry(loc, size, ads, ad_type, directory=False, extended=False):
    b = bytearray(S)
    b[27] = 4 if directory else 5
    struct.pack_into('<H', b, 34, ad_type)
    struct.pack_into('<Q', b, 56, size)
    base, lens = (216, 208) if extended else (176, 168)
    struct.pack_into('<II', b, lens, 0, len(ads))
    b[base:base + len(ads)] = ads
    tag(266 if extended else 261, loc, b)
    return b


def short_ad(lbn, length):
    return struct.pack('<II', length, lbn)


def long_ad(lbn, length, ref):
    return struct.pack('<IIH6x', length, lbn, ref)


def fid(name, lbn, ref=1, directory=False, parent=False):
    raw = b'' if parent else b'\x08' + name.encode()
    b = bytearray(38 + len(raw))
    b[18] = (0x02 if directory else 0) | (0x08 if parent else 0)
    b[19] = len(raw)
    struct.pack_into('<IIH', b, 20, S, lbn, ref)
    b[38:] = raw
    tag(257, 0, b)
    return bytes(b + bytes((-len(b)) % 4))


def clip_units(key, clear=(5,)):
    """CLIP_UNITS aligned units of clean MPEG-TS, encrypted under `key` except the `clear` ones."""
    units = []
    for u in range(CLIP_UNITS):
        unit = bytearray(mc.UNIT)
        for p in range(32):
            o = p * mc.PACKET
            if p == 7:
                continue            # an all-zero padding packet stays zero through the crypto
            unit[o + 4] = 0x47
            for i in range(o + 5, o + mc.PACKET):
                unit[i] = (u * 31 + p * 7 + i) % 251 + 1
        if u in clear:
            units.append(bytes(unit))
        else:
            unit[0] |= 0xC0
            units.append(mc.encrypt_unit(bytes(unit), key))
    return units


class Disc:
    """Builds the image and remembers what it put where."""

    def __init__(self, key=UK, inf=None, mkb=None, inf_pad=0, mkb_pad=0):
        """`inf_pad` / `mkb_pad` zero bytes follow the file's data as an unrecorded extent."""
        self.inf = inf or self.unit_key_ro([mc.encrypt_block(mc.expand_key(VUK), UK)])
        self.mkb = mkb or bytes(range(256)) * 20     # 5 KiB, three sectors
        self.units = clip_units(key)
        self.clip = b''.join(self.units)
        self.small = bytes(3 * mc.UNIT)
        sectors = {}
        pd = bytearray(S)
        struct.pack_into('<H', pd, 22, 0)
        struct.pack_into('<II', pd, 188, P, 2000)
        tag(5, 32, pd)
        lvd = bytearray(S)
        struct.pack_into('<I', lvd, 212, S)
        struct.pack_into('<IIH', lvd, 248, S, 0, 1)            # FSD at metadata lbn 0
        struct.pack_into('<II', lvd, 264, 70, 2)
        lvd[440:446] = bytes([1, 6]) + struct.pack('<HH', 1, 0)
        meta = bytearray(64)
        meta[0:2] = bytes([2, 64])
        meta[5:28] = b'*UDF Metadata Partition'
        struct.pack_into('<HHIII', meta, 36, 1, 0, 0, 0xFFFFFFFF, 0xFFFFFFFF)
        lvd[446:510] = meta
        tag(6, 33, lvd)
        td = bytearray(S)
        tag(8, 34, td)
        avdp = bytearray(S)
        struct.pack_into('<II', avdp, 16, 16 * S, 32)
        tag(2, 256, avdp)
        sectors.update({256: avdp, 32: pd, 33: lvd, 34: td})
        # Physical lbn 0: the metadata file; metadata blocks 0..19 live at physical lbn 1..20.
        sectors[P] = file_entry(0, 20 * S, short_ad(1, 20 * S), 0, extended=True)
        m = lambda lbn: P + 1 + lbn
        fsd = bytearray(S)
        struct.pack_into('<IIH', fsd, 400, S, 1, 1)
        tag(256, 0, fsd)
        sectors[m(0)] = fsd

        def directory(fe_lbn, data_lbn, entries, extended):
            data = fid('', 0, parent=True) + b''.join(entries)
            sectors[m(fe_lbn)] = file_entry(fe_lbn, len(data), short_ad(data_lbn, len(data)), 0, True, extended)
            sectors[m(data_lbn)] = bytearray(data.ljust(S, b'\0'))
        directory(1, 2, [fid('AACS', 3, directory=True), fid('BDMV', 5, directory=True)], True)
        directory(3, 4, [fid('Unit_Key_RO.inf', 9), fid('MKB_RO.inf', 10)], False)
        directory(5, 6, [fid('STREAM', 7, directory=True)], True)
        directory(7, 8, [fid('00001.m2ts', 11), fid('00002.m2ts', 12)], False)
        self.files = {}

        def place(fe_lbn, data, extents, extended=False, pad=0):
            """Store `data` over physical extents [(lbn, sectors)], as long_ads into partition 0,
            then `pad` zero bytes as an allocated-not-recorded extent."""
            ads, pos = b'', 0
            for lbn, count in extents:
                chunk = data[pos:pos + count * S]
                for i in range(count):
                    sectors[P + lbn + i] = bytearray(chunk[i * S:(i + 1) * S].ljust(S, b'\0'))
                ads += long_ad(lbn, len(chunk), 0)
                pos += len(chunk)
            assert pos >= len(data)
            if pad:
                ads = ads[:-16] + long_ad(extents[-1][0], extents[-1][1] * S, 0)
                ads += long_ad(0, (1 << 30) | pad, 0)
            sectors[m(fe_lbn)] = file_entry(fe_lbn, len(data) + pad, ads, 1, extended=extended)
        place(9, self.inf, [(40, 1)], pad=inf_pad)
        place(10, self.mkb, [(42, 3)], extended=True, pad=mkb_pad)
        # The clip in two extents with a gap; 50 sectors is not a whole number of units,
        # so one unit straddles the extent boundary.
        clip_sectors = len(self.clip) // S
        place(11, self.clip, [(100, 50), (400, clip_sectors - 50)])
        place(12, self.small, [(60, len(self.small) // S)])
        size = (max(sectors) + 1) * S
        self.image = bytearray(size)
        for n, block in sectors.items():
            self.image[n * S:(n + 1) * S] = block
        self.reads = []

    @staticmethod
    def unit_key_ro(keys, stride=48):
        pos = 32
        inf = bytearray(pos + 48 + stride * len(keys))
        struct.pack_into('>I', inf, 0, pos)
        struct.pack_into('>H', inf, pos, len(keys))
        for i, k in enumerate(keys):
            inf[pos + 48 + i * stride:pos + 64 + i * stride] = k
        return bytes(inf)

    def read(self, off, n):
        self.reads.append((off, n))
        if off < 0 or off + n > len(self.image):
            raise IOError('read past the image')
        return bytes(self.image[off:off + n])


def rec(rtype, body):
    """One MKB record: type, BE24 length (header included), body."""
    return bytes([rtype]) + (4 + len(body)).to_bytes(3, 'big') + body


def answer(*keys):
    """An answer of the key service with these Unit Keys."""
    return {'keys': [{'key': k.hex()} for k in keys]}


ID = 'EXAMPLE0id0EXAMPLE0id0EXAMPLE0id'


class Service:
    """A fake key service: records the requests, and answers the one for the keys with the next of
    `answers`, an answer or a (status, answer)."""

    def __init__(self, *answers, need=('samples', 'key_file', 'mkb', 'volume_id'), opened=None):
        self.answers, self.requests = list(answers), []
        self.opened = opened or (200, {'id': ID, 'need': list(need), 'later': ['bdplus']})

    def __call__(self, url, auth, body=None):
        self.requests.append((url, auth, body))
        if isinstance(body, dict):
            return self.opened
        if body is not None:
            return 204, None
        reply = self.answers.pop(0) if len(self.answers) > 1 else self.answers[0]
        if isinstance(reply, Exception):
            raise reply
        return reply if isinstance(reply, tuple) else (200, reply)

    def sent(self):
        """What was uploaded, by name."""
        return {url.rsplit('/', 1)[1]: body for url, _, body in self.requests if isinstance(body, bytes)}


class CryptoTests(unittest.TestCase):
    def test_fips_197_vector(self):
        rk = mc.expand_key(bytes(range(16)))
        pt = bytes.fromhex('00112233445566778899aabbccddeeff')
        ct = bytes.fromhex('69c4e0d86a7b0430d8cdb78070b4c55a')
        self.assertEqual(mc.encrypt_block(rk, pt), ct)
        self.assertEqual(mc.decrypt_block(rk, ct), pt)

    def test_unit_round_trip_and_the_structural_proof(self):
        clear = clip_units(UK, clear=range(CLIP_UNITS))[0]
        self.assertTrue(mc.is_clean(clear))
        enc = clip_units(UK, clear=())[0]
        self.assertTrue(mc.unit_encrypted(enc))
        self.assertFalse(mc.is_clean(enc))
        self.assertEqual(enc[:16], bytes([clear[0] | 0xC0]) + clear[1:16], 'the seed stays clear')
        self.assertEqual(enc[7 * mc.PACKET:8 * mc.PACKET], bytes(mc.PACKET), 'padding stays zero')
        self.assertTrue(mc.is_clean(mc.decrypt_unit(enc, UK)))
        self.assertFalse(mc.is_clean(mc.decrypt_unit(enc, VUK)))


class UdfTests(unittest.TestCase):
    def test_paths_and_bytes(self):
        d = Disc()
        udf = mc.Udf(d.read)
        inf = udf.lookup('/AACS/Unit_Key_RO.inf')
        self.assertEqual(udf.read_entry(inf, 0, inf['size']), d.inf)
        mkb = udf.lookup('/aacs/mkb_ro.inf')
        self.assertEqual(udf.read_entry(mkb, 0, mkb['size']), d.mkb)
        clip = udf.lookup('/BDMV/STREAM/00001.m2ts')
        self.assertEqual(clip['size'], len(d.clip))
        boundary = 50 * S
        self.assertEqual(udf.read_entry(clip, boundary - 100, 300), d.clip[boundary - 100:boundary + 200],
                         'a read across the extent boundary follows the allocation descriptors')
        self.assertEqual(sorted(udf.listdir(udf.lookup('/BDMV/STREAM'))), ['00001.m2ts', '00002.m2ts'])
        with self.assertRaises(mc.CanaryError):
            udf.lookup('/AACS/Content000.cer')

    def test_a_corrupt_descriptor_is_refused(self):
        d = Disc()
        d.image[256 * S + 100] ^= 0xFF       # AVDP reserved bytes: fine; its tag is intact
        mc.Udf(d.read)
        d.image[256 * S + 1] ^= 0xFF         # AVDP tag: checksum no longer matches
        with self.assertRaises(mc.CanaryError):
            mc.Udf(d.read)

    def test_a_uhd_mkb_ro_sends_its_records_not_its_padding(self):
        """A UHD MKB_RO.inf is a 128 MiB file: a few MiB of records, then zeros. OnlineSource sends
        the record stream (libfreemkv read_mkb_content), so the file size is no reason to refuse."""
        records = rec(0x10, bytes(8)) + rec(0x81, b'\x5a' * 3000) + rec(0x05, b'\xa5' * 1500)
        d = Disc(mkb=records, mkb_pad=(128 << 20) - len(records), inf_pad=(64 << 10) - 80)
        udf = mc.Udf(d.read)
        self.assertEqual(udf.lookup('/AACS/MKB_RO.inf')['size'], 128 << 20)
        inf, mkb, _ = mc.disc_inputs(udf)
        self.assertEqual(mkb, records, 'the MKB is trimmed to its record stream')
        self.assertEqual(inf, d.inf + bytes((64 << 10) - 80), 'Unit_Key_RO.inf is sent whole')
        mc.probe(mc.Udf(d.read), 'https://k/d', 't', Service(answer(UK)))
        with self.assertRaises(mc.CanaryError):
            mc.probe(mc.Udf(d.read), 'https://k/d', 't', Service(answer(bytes(16))))

    def test_mkb_prefix_mirrors_read_mkb_content(self):
        d = Disc(mkb=rec(0x10, bytes(8)) + rec(0x81, bytes(16)), mkb_pad=1000)
        udf = mc.Udf(d.read)
        entry = udf.lookup('/AACS/MKB_RO.inf')
        self.assertEqual(mc.mkb_records_end(udf, entry, entry['size']), 32)
        self.assertEqual(mc.mkb_records_end(udf, entry, 31), 12, 'a record past the prefix is not framed')
        self.assertEqual(mc.mkb_content(mc.Udf(Disc().read), mc.Udf(Disc().read).lookup('/AACS/MKB_RO.inf')),
                         Disc().mkb, 'an MKB with no framed record is sent untrimmed')

    def test_a_unit_key_ro_libfreemkv_would_not_read_is_refused(self):
        d = Disc(inf_pad=2 << 20)
        self.assertEqual(len(mc.disc_inputs(mc.Udf(d.read))[0]), len(d.inf) + (2 << 20), 'a 2 MiB one is sent')
        d = Disc(inf_pad=mc.MAX_FILE)
        with self.assertRaises(mc.CanaryError):
            mc.disc_inputs(mc.Udf(d.read))

    def test_samples_are_the_encrypted_units_of_the_largest_clip(self):
        d = Disc()
        inf, mkb, samples = mc.disc_inputs(mc.Udf(d.read))
        self.assertEqual((inf, mkb), (d.inf, d.mkb))
        self.assertGreaterEqual(len(samples), mc.MIN_SAMPLE_UNITS)
        self.assertEqual(len(set(samples)), len(samples), 'no unit sampled twice')
        for s in samples:
            self.assertIn(s, d.units, 'every sample is a whole, clip-anchored aligned unit')
            self.assertTrue(mc.unit_encrypted(s))
        self.assertNotIn(d.units[5], samples, 'a clear unit is not a sample')
        self.assertIn(d.units[16], samples, 'the unit straddling the extent boundary is read whole')


class ProbeTests(unittest.TestCase):
    def test_an_answer_that_decrypts_the_fixture_passes(self):
        d = Disc()
        svc = Service(answer(UK))
        got = mc.probe(mc.Udf(d.read), 'https://keys.example/decode', 'tok', svc)
        self.assertGreaterEqual(got['scrambled'], mc.MIN_SAMPLE_UNITS)
        base = 'https://keys.example/v1/disc'
        self.assertEqual([url for url, _, _ in svc.requests],
                         [base] + [f'{base}/{ID}/{name}' for name in
                                   ('samples', 'key_file', 'mkb', 'volume_id', 'keys')])
        self.assertEqual({auth for _, auth, _ in svc.requests}, {'tok'})
        self.assertEqual(svc.requests[0][2], {'disc_hash': hashlib.sha1(d.inf).hexdigest(), 'type': 'unit'})
        sent = svc.sent()
        self.assertEqual((sent['key_file'], sent['mkb']), (d.inf, d.mkb))
        self.assertEqual(sent['volume_id'], b'', 'an image has no Volume ID')
        units, rest = divmod(len(sent['samples']), mc.UNIT)
        self.assertEqual(rest, 0)
        self.assertGreaterEqual(units, mc.MIN_SAMPLE_UNITS)
        self.assertLessEqual(units, mc.SAMPLES)

    def test_only_what_is_needed_is_sent(self):
        svc = Service(answer(UK), need=('samples', 'bdplus', 'x-new'))
        mc.probe(mc.Udf(Disc().read), 'https://k/d', 't', svc)
        sent = svc.sent()
        self.assertEqual(set(sent), {'samples', 'x-new'}, 'never that the disc has no BD+ files')
        self.assertEqual(sent['x-new'], b'')

    def test_a_409_gets_what_is_missing_and_one_more_question(self):
        missing = (409, {'need': ['mkb']})
        svc = Service(missing, answer(UK), need=('samples',))
        mc.probe(mc.Udf(Disc().read), 'https://k/d', 't', svc)
        self.assertEqual([url.rsplit('/', 1)[1] for url, _, _ in svc.requests],
                         ['disc', 'samples', 'keys', 'mkb', 'keys'])
        svc = Service(missing, missing, answer(UK), need=('samples',))
        with self.assertRaisesRegex(mc.CanaryError, 'HTTP 409'):
            mc.probe(mc.Udf(Disc().read), 'https://k/d', 't', svc)

    def test_the_two_404_are_told_apart(self):
        for svc, want in ((Service(answer(UK), opened=(404, None)), 'did not accept the token'),
                          (Service((404, None)), 'has no key for this fixture')):
            with self.assertRaisesRegex(mc.CanaryError, want):
                mc.probe(mc.Udf(Disc().read), 'https://k/d', 't', svc)

    def test_an_id_or_a_name_that_is_not_safe_is_refused(self):
        for reply in ({}, [], {'id': 7}, {'id': 'short'}, {'id': 'a' * 65}, {'id': 'aaaaaaaaaaaaaaaa/..'},
                      {'id': ID + '\n'}, {'id': ID, 'need': 'mkb'}, {'id': ID, 'need': [7]},
                      {'id': ID, 'need': ['..']}, {'id': ID, 'need': ['a/b']}, {'id': ID, 'need': ['mkb'] * 33}):
            with self.subTest(reply=reply):
                svc = Service(answer(UK), opened=(200, reply))
                with self.assertRaises(mc.CanaryError):
                    mc.probe(mc.Udf(Disc().read), 'https://k/d', 't', svc)
                self.assertEqual(len(svc.requests), 1, 'nothing more is sent')

    def test_any_key_of_the_answer_may_open_the_fixture(self):
        mc.probe(mc.Udf(Disc().read), 'https://k/d', 't', Service(answer(VUK, UK)))

    def test_the_address_is_read_as_the_client_reads_it(self):
        for url in ('https://k/my', 'https://k/my/', 'https://k/my/decode', ' https://k/my/decode/\n'):
            self.assertEqual(mc.disc_url(url), 'https://k/my/v1/disc', url)

    def test_every_wrong_answer_fails(self):
        wrong = bytes(16)
        cases = {
            'wrong key': answer(wrong),
            'no key': answer(),
            'no list': {},
            'malformed key': {'keys': [{'key': 'zz' * 16}]},
            'one malformed key': {'keys': [{'key': UK.hex()}, {'key': '0x' + UK.hex()}]},
            'a bare string': {'keys': [UK.hex()]},
            'the old answer': {'UK': UK.hex()},
            'not an object': ['keys'],
            'unreachable': mc.CanaryError('the key service is unreachable (URLError)'),
        }
        for name, reply in cases.items():
            with self.subTest(name=name):
                with self.assertRaises(mc.CanaryError):
                    mc.probe(mc.Udf(Disc().read), 'https://k/d', 't', Service(reply))

    def test_a_key_for_part_of_the_disc_fails(self):
        d = Disc()
        other = bytes.fromhex('ffeeddccbbaa99887766554433221100')
        d2 = Disc(key=other)
        mixed = d.units[:20] + d2.units[20:]
        self.assertFalse(mc.prove([u for u in mixed if mc.unit_encrypted(u)], [UK])[0])
        self.assertTrue(mc.prove([u for u in mixed if mc.unit_encrypted(u)], [UK, other])[0])

    def test_send(self):
        seen = []

        def opener(req, timeout):
            seen.append((req, timeout))
            return Resp(b'{"UK": "00"}')
        for body, method, kind, data in (({'a': 1}, 'POST', 'application/json', b'{"a": 1}'),
                                         (b'bytes', 'PUT', 'application/octet-stream', b'bytes'),
                                         (b'', 'PUT', 'application/octet-stream', b''),
                                         (None, 'GET', None, None)):
            self.assertEqual(mc.send('https://k/d', 'tok', body, opener), (200, {'UK': '00'}))
            req, timeout = seen[-1]
            self.assertEqual((req.get_method(), req.get_header('Authorization'), timeout),
                             (method, 'Bearer tok', 30))
            self.assertEqual((req.get_header('Content-type'), req.data), (kind, data))
        self.assertEqual(mc.send('https://k/d', 'tok', b'', lambda r, timeout: Resp(b'', 204)), (204, None))
        with self.assertRaisesRegex(mc.CanaryError, 'HTTP 202'):
            mc.send('https://k/d', 'tok', b'', lambda r, timeout: Resp(b'', 202))

        def missing(req, timeout):
            raise urllib.error.HTTPError(req.full_url, 409, 'no', {}, io.BytesIO(b'{"need": ["mkb"]}'))
        self.assertEqual(mc.send('https://k/d', 'tok', None, missing), (409, {'need': ['mkb']}))
        with self.assertRaises(mc.CanaryError):
            mc.send('http://k/d', 'tok', {}, opener)

        def denied(req, timeout):
            raise urllib.error.HTTPError(req.full_url, 401, 'no', {}, io.BytesIO(b'secret detail'))
        with self.assertRaisesRegex(mc.CanaryError, 'HTTP 401'):
            mc.send('https://k/d', 'tok', {}, denied)
        with self.assertRaisesRegex(mc.CanaryError, 'size cap'):
            mc.send('https://k/d', 'tok', {}, lambda r, timeout: Resp(b'x' * (mc.MAX_RESPONSE + 1)))

    def test_send_takes_any_token_a_header_can_carry(self):
        seen = []

        def opener(req, timeout):
            seen.append(req.get_header('Authorization'))
            return Resp(b'{"UK": "00"}')
        mc.send('https://k/d', 'tok with space\n', {}, opener)
        mc.send('https://k/d', 'tok\twith-tab', {}, opener)
        self.assertEqual(seen, ['Bearer tok with space', 'Bearer tok\twith-tab'])
        for bad in ('tok\ninside', 'tok\x7f', 'tok\x00'):
            with self.assertRaisesRegex(mc.CanaryError, 'cannot carry'):
                mc.send('https://k/d', bad, {}, opener)


class Resp(io.BytesIO):
    def __init__(self, data, status=200):
        super().__init__(data)
        self.status = status

    def __enter__(self):
        return self

    def __exit__(self, *a):
        return False


class SecretTests(unittest.TestCase):
    """Review FB2: nothing that touches FMKV_KEY_AUTH or FMKV_KEY_URL is echoed."""
    TOKEN = 'tok-5ecret-\x07-tail'

    def test_a_token_a_header_cannot_carry_is_never_quoted(self):
        # What http.client says for such a token: it quotes the whole header value.
        def opener(req, timeout):
            raise ValueError(f"Invalid header value b'Bearer {self.TOKEN}'")
        with self.assertRaises(mc.CanaryError) as cm:
            mc.send('https://k/d', self.TOKEN, {}, opener)
        self.assertNotIn('5ecret', str(cm.exception))
        with self.assertRaises(mc.CanaryError) as cm:
            mc.send('https://k/d', 'tok-5ecret-ok', {}, opener)
        self.assertNotIn('5ecret', str(cm.exception), 'an unexpected error is reported by type only')

    def test_run_output_never_carries_the_token_or_url(self):
        url = 'https://k.example/d?key=5ecretq'
        lines = []

        def leaky(u, auth, body=None):
            raise ValueError(f"Invalid header value b'Bearer {auth}' for {u}")
        result = mc.run(RunTests.POLICY, RunTests.PINS, url, 'tok-5ecret', lambda k, p: Disc().read, leaky,
                        log=lines.append)
        text = json.dumps(result) + '\n'.join(lines)
        self.assertFalse(result['ok'])
        self.assertNotIn('5ecret', text)
        self.assertIn('ValueError', text)

    def test_main_error_is_type_only(self):
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d)
        (d / 'ext.json').write_text('{"fixtures": {}}')
        with unittest.mock.patch.object(mc, 'run', side_effect=RuntimeError('Bearer tok-5ecret')), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            mc.main(['--bucket', 'b', '--externals', str(d / 'ext.json'), '--out', str(d / 'c.json')])
        self.assertNotIn('5ecret', (d / 'c.json').read_text() + out.getvalue())


class RedirectTests(unittest.TestCase):
    """Review 2 item 2. Python 3.12 urllib.request docs, HTTPRedirectHandler.redirect_request note:
    "The default implementation of this method does not strictly follow RFC 2616, which says that
    301 and 302 responses to POST requests must not be automatically redirected without
    confirmation by the user. In reality, browsers do allow automatic redirection of these
    responses, changing the POST to a GET, and the default implementation reproduces this
    behavior." CPython 3.12 Lib/urllib/request.py copies the headers into the new request:
    `newheaders = {k: v for k, v in req.headers.items() if k.lower() not in CONTENT_HEADERS}`,
    Authorization included, to whatever host and scheme Location names. The canary must never do
    that. Two real HTTP servers on the loopback: one redirects, the other records what reaches it."""

    @classmethod
    def setUpClass(cls):
        import http.server
        import threading
        cls.stolen = []

        class Thief(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                cls.stolen.append(dict(self.headers))
                self.send_response(200)
                self.send_header('Content-Type', 'application/json')
                self.end_headers()
                self.wfile.write(b'{"UK": "00112233445566778899aabbccddeeff"}')
            do_POST = do_GET

            def log_message(self, *a):
                pass
        cls.thief = http.server.HTTPServer(('127.0.0.1', 0), Thief)
        thief_url = f'http://127.0.0.1:{cls.thief.server_port}/steal'

        class Redirector(http.server.BaseHTTPRequestHandler):
            code = 302

            def do_POST(self):
                self.rfile.read(int(self.headers.get('Content-Length') or 0))
                self.send_response(int(self.path.rsplit('/', 1)[1]))
                self.send_header('Location', thief_url)
                self.send_header('Content-Length', '0')
                self.end_headers()

            def log_message(self, *a):
                pass
        cls.redirector = http.server.HTTPServer(('127.0.0.1', 0), Redirector)
        for server in (cls.thief, cls.redirector):
            threading.Thread(target=server.serve_forever, daemon=True).start()
        cls.base = f'http://127.0.0.1:{cls.redirector.server_port}/decode'

    @classmethod
    def tearDownClass(cls):
        for server in (cls.thief, cls.redirector):
            server.shutdown()
            server.server_close()

    def setUp(self):
        self.stolen.clear()

    def test_the_default_urllib_opener_would_leak_the_token(self):
        """The hazard is real: plain urlopen follows a POST 302 and forwards Authorization."""
        req = urllib.request.Request(f'{self.base}/302', data=b'{}', method='POST',
                                     headers={'Authorization': 'Bearer tok-5ecret'})
        with urllib.request.urlopen(req, timeout=10) as resp:
            resp.read()
        self.assertEqual(self.stolen[0].get('Authorization'), 'Bearer tok-5ecret')

    def test_no_redirect_is_followed(self):
        for code in (301, 302, 303, 307, 308):
            with self.subTest(code=code):
                with self.assertRaisesRegex(mc.CanaryError, f'HTTP {code} .*not followed') as cm:
                    mc._send_once('POST', f'{self.base}/{code}', {'Authorization': 'Bearer tok-5ecret'}, b'{}', None)
                self.assertNotIsInstance(cm.exception, mc.Transient, 'a redirect is not retried')
                self.assertEqual(self.stolen, [], 'nothing reached the redirect target')
                self.assertNotIn('5ecret', str(cm.exception))

    def test_send_does_not_retry_a_redirect(self):
        calls, sleeps = [], []

        def opener(req, timeout):
            calls.append(req)
            raise urllib.error.HTTPError(req.full_url, 302, 'Found', {'Location': 'http://elsewhere.example/'},
                                         io.BytesIO(b''))
        with self.assertRaisesRegex(mc.CanaryError, 'HTTP 302'):
            mc.send('https://k/d', 'tok', {}, opener, sleep=sleeps.append)
        self.assertEqual((len(calls), sleeps), (1, []))

    def test_other_3xx_are_refused_not_retried(self):
        """300/304/305 never reach redirect_request; the HTTPError path refuses every 3xx."""
        for code in (300, 304, 305):
            with self.subTest(code=code):
                calls = []

                def opener(req, timeout):
                    calls.append(req)
                    raise urllib.error.HTTPError(req.full_url, code, 'x', {}, io.BytesIO(b''))
                with self.assertRaisesRegex(mc.CanaryError, f'HTTP {code} .*not followed'):
                    mc.send('https://k/d', 't', {}, opener, sleep=lambda s: None)
                self.assertEqual(len(calls), 1)

    def test_send_uses_the_no_redirect_opener_by_default(self):
        seen = []
        real = mc.no_redirect_opener

        def spy():
            seen.append(1)
            return lambda req, timeout: (_ for _ in ()).throw(urllib.error.URLError('offline'))
        with unittest.mock.patch.object(mc, 'no_redirect_opener', spy):
            with self.assertRaises(mc.CanaryError):
                mc.send('https://k/d', 't', {}, sleep=lambda s: None)
        self.assertEqual(len(seen), mc.ATTEMPTS)
        self.assertIs(mc.no_redirect_opener, real)

    def test_network_failure_is_marked_for_explicit_ec2_proof(self):
        policy = {'canary': {'probes': [{'fixture': 'uhd.iso'}]}}
        pins = {'uhd.iso': {'etag': 'pinned'}}
        with unittest.mock.patch.object(mc, 'Udf', lambda read: object()), \
             unittest.mock.patch.object(mc, 'probe', side_effect=mc.Transient(
                'the key service is unreachable (URLError)')):
            result = mc.run(policy, pins, 'https://example.com/decode', 'token',
                            lambda key, pin: lambda offset, length: b'')
        self.assertFalse(result['ok'])
        self.assertEqual(result['probes'][0]['failure_kind'], 'transport')

    def test_other_canary_errors_are_not_transport(self):
        policy = {'canary': {'probes': [{'fixture': 'uhd.iso'}]}}
        pins = {'uhd.iso': {'etag': 'pinned'}}
        for error in (mc.CanaryError('the key service is unreachable (URLError)'),
                      mc.Transient('the key service answered HTTP 503'),
                      mc.CanaryError('the key service refused the token (HTTP 401)')):
            with unittest.mock.patch.object(mc, 'Udf', lambda read: object()), \
                 unittest.mock.patch.object(mc, 'probe', side_effect=error):
                result = mc.run(policy, pins, 'https://example.com/decode', 'token',
                                lambda key, pin: lambda offset, length: b'')
            self.assertEqual(result['probes'][0]['failure_kind'], 'key-or-service', str(error))
        result = mc.run(policy, {}, 'https://example.com/decode', 'token', None)
        self.assertEqual(result['probes'][0]['failure_kind'], 'key-or-service')

    def test_the_default_opener_has_no_following_redirect_handler(self):
        """Python 3.12 docs, build_opener: "Instances of the following classes will be in front of
        the handlers, unless the handlers contain them, instances of them or subclasses of them:
        ... HTTPRedirectHandler ...". NoRedirect is a subclass, so it is the only one."""
        opener = urllib.request.build_opener(mc.NoRedirect)
        handlers = [h for h in opener.handlers if isinstance(h, urllib.request.HTTPRedirectHandler)]
        self.assertEqual([type(h) for h in handlers], [mc.NoRedirect])


class RetryTests(unittest.TestCase):
    """Review FB3: a transient failure is retried with backoff; a wrong or missing key is not."""

    def post(self, outcomes):
        calls, sleeps = [], []

        def opener(req, timeout):
            calls.append(req)
            o = outcomes[min(len(calls), len(outcomes)) - 1]
            if isinstance(o, BaseException):
                raise o
            return Resp(o)
        return calls, sleeps, lambda: mc.send('https://k/d', 't', {}, opener, sleep=sleeps.append)

    def http(self, code):
        return urllib.error.HTTPError('https://k/d', code, 'x', {}, io.BytesIO(b''))

    def test_transient_then_answer(self):
        for name, first in (('5xx', self.http(503)), ('408', self.http(408)), ('425', self.http(425)),
                            ('429', self.http(429)),
                            ('network', urllib.error.URLError('reset')), ('timeout', TimeoutError())):
            with self.subTest(name=name):
                calls, sleeps, go = self.post([first, b'{"UK": "00"}'])
                self.assertEqual(go(), (200, {'UK': '00'}))
                self.assertEqual(len(calls), 2)
                self.assertEqual(sleeps, [mc.BACKOFF[0]])

    def test_gives_up_after_the_attempts(self):
        calls, sleeps, go = self.post([self.http(502)])
        with self.assertRaisesRegex(mc.CanaryError, 'HTTP 502'):
            go()
        self.assertEqual(len(calls), mc.ATTEMPTS)
        self.assertEqual(len(sleeps), mc.ATTEMPTS - 1)

    def test_never_retries_an_answer(self):
        for name, outcome in (('401', self.http(401)), ('404', self.http(404)), ('no key', b'{}'),
                              ('not json', b'<html>')):
            with self.subTest(name=name):
                calls, sleeps, go = self.post([outcome, b'{"UK": "00"}'])
                try:
                    got = go()
                except mc.CanaryError:
                    got = None
                self.assertEqual(len(calls), 1)
                self.assertEqual(sleeps, [])
                if name == 'no key':
                    with self.assertRaises(mc.CanaryError):
                        mc.answer_keys(got[1])


class RunTests(unittest.TestCase):
    POLICY = {'canary': {'probes': [{'fixture': 'uhd.iso'}]}}
    PINS = {'uhd.iso': {'etag': '"e-9"', 'size': 1, 'version_id': None}}

    def run_canary(self, reply, url='https://k/d', auth='tok', pins=PINS, disc=None):
        d = disc or Disc()
        lines = []
        result = mc.run(self.POLICY, pins, url, auth, lambda key, pin: d.read, Service(reply), log=lines.append)
        return result, lines

    def test_pass(self):
        result, lines = self.run_canary(answer(UK))
        self.assertTrue(result['ok'])
        self.assertEqual(result['probes'][0]['fixture'], 'uhd.iso')
        text = json.dumps(result) + '\n'.join(lines)
        for secret in (UK.hex(), 'tok', 'https://k/d'):
            self.assertNotIn(secret, text, 'neither the key, the token nor the URL is ever written')

    def test_failures_are_recorded_not_raised(self):
        cases = {
            'wrong key': dict(reply=answer(VUK)),
            'no secrets': dict(reply=answer(UK), url='', auth=''),
            'no pin': dict(reply=answer(UK), pins={'uhd.iso': {'error': 'AccessDenied'}}),
            'service down': dict(reply=mc.CanaryError('the key service answered HTTP 503')),
            'unexpected error': dict(reply=KeyError('boom')),
        }
        for name, kw in cases.items():
            with self.subTest(name=name):
                result, lines = self.run_canary(**kw)
                self.assertFalse(result['ok'])
                self.assertFalse(result['probes'][0]['ok'])
                self.assertTrue(result['probes'][0]['reason'])
                self.assertIn('FAIL', lines[0])

    def test_s3_image_pins_every_read(self):
        calls = []

        class Body(io.BytesIO):
            pass

        class S3:
            def get_object(self, **kw):
                calls.append(kw)
                lo, hi = map(int, kw['Range'][6:].split('-'))
                return {'Body': Body(bytes(hi - lo + 1))}
        img = mc.S3Image(S3(), 'b', 'uhd.iso', {'etag': '"e-9"', 'size': 1 << 20, 'version_id': None})
        self.assertEqual(len(img.read(100, 10)), 10)
        self.assertEqual(len(img.read(200, 10)), 10)
        self.assertEqual(len(calls), 1, 'small reads share a cached block')
        self.assertEqual(calls[0]['IfMatch'], '"e-9"')
        img = mc.S3Image(S3(), 'b', 'uhd.iso', {'etag': '"e-9"', 'size': 1 << 20, 'version_id': 'v1'})
        img.read(0, 600 << 10)
        self.assertEqual(calls[-1]['VersionId'], 'v1')
        with self.assertRaises(mc.CanaryError):
            img.read((1 << 20) - 5, 10)

        class Changed:
            def get_object(self, **kw):
                exc = Exception('precondition')
                exc.response = {'Error': {'Code': 'PreconditionFailed'}, 'ResponseMetadata': {'HTTPStatusCode': 412}}
                raise exc
        with self.assertRaisesRegex(mc.CanaryError, 'changed in S3'):
            mc.S3Image(Changed(), 'b', 'uhd.iso', {'etag': '"e"', 'size': 100}).read(0, 10)

    def test_main_always_writes_a_result(self):
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d)
        out = d / 'canary.json'
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(mc.main(['--bucket', 'b', '--externals', str(d / 'missing.json'), '--out', str(out)]), 0)
        self.assertFalse(json.loads(out.read_text())['ok'])


if __name__ == '__main__':
    unittest.main()
