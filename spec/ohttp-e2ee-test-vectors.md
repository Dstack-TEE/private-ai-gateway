# OHTTP E2EE test vectors

These vectors pin the wire format of [OHTTP E2EE](ohttp-e2ee.md): the X-Wing
key configuration, a sealed chunked request, and chunked responses as the
reference gateway seals them, directly and through a relay that holds the API
key.

[`tools/ohttp-vectors`](tools/ohttp-vectors/src/main.rs) writes this file with
the Rust `ohttp` and `bhttp` crates the reference gateway uses:

```sh
cargo run --manifest-path spec/tools/ohttp-vectors/Cargo.toml > spec/ohttp-e2ee-test-vectors.md
```

Sealing is randomized (the request's HPKE encapsulation and each response
nonce), so each run writes different bytes, and any run is a valid set. The
key derives from a fixed seed, so a recipient can open the request. A client
opens the responses with the request's response secret: the 32 bytes its HPKE
context exports under the label `message/bhttp chunked response`, from which
RFC 9458 §4.4 derives each response's key and nonce with `enc` and the
response nonce. The TypeScript client checks every vector
(`clients/verifier-ts/test/ohttp-vectors.test.ts`).

Values are lowercase hex, wrapped at 128 digits.

## 1. Key configuration

| Input | Value |
| --- | --- |
| X-Wing `DeriveKeyPair` seed | 32 × `0x05` |
| OHTTP key identifier | `0x2a` |
| Suite | KEM `0x647a`, KDF `0x0001`, AEAD `0x0002` |

The 1225-byte key configuration is the keyset entry's `public_key`. In `application/ohttp-keys` it follows its 2-byte length, `04c9`.

**`key_config`**

```text
2a647aec4baed4686e93b458bc3897f2f81ba7420b683c4c7526bf06935fe16a59a63a5498d969df3a0e2ae755560c87996900095aadf2290b84188f22dab386
141294e7a616409dba58ce3a5c6080a9a1dbe580208b64308a22bf0856fa9a19dc5a3d4f7c83cff5440ed41cc075cc17556f770186a0804a1d887e1a673a7998
6338111a448230d971232fb5b097154789a67603235fc4607708a7c84a0443f35755948035271a84768c289f205e626b6bb1bc8e0c845c76a3801dda64e0401e
ec210a5b2953f3c97b8f1c43997b22f2499497b99e0132a82bd574b5823ec346a3cd4cb93958962d0338cf726dc4e1800955c5a85a3ceb431897c9309fd87ea6
9668e0812c950622e8b36be1ec182b316802c78bfb3145bea58736555b8c893d55b54adc8aca80d005031b028c090f30852c9046cca7b4b612517329a18aadc1
c7d3b58fe989347086b8bb5b93b7b13ea323a27381115f1913edd850efa84f16eb9530316ecf136a77aa90b685aac9144ea4570ea1812a460812691767459c06
ecd3190ea087c3fa88da906f08b82e558b9a0764cd6aa338a79aa77969c4a2663afe72b858309b8da2170eec3964c86bedb79171221095964735f65b42fb30dc
ec6ff7565201b78918eaab028b1a6e0b91fde4735918c127f5ad8a400101e5bf05f4c0eca28fc737bda998b90ea4a95e525af7b3aecd71189c1a82639c78524a
6c94a184b6e74293dc369ba4311ae46772e71aaa565d52b6176046cc1ff64903fb35fcb6bf9a67c39ada3547f71d52da3bec535255d21f49b415e512aee797c2
f9d0c6d0e123e65691eb671626116b13c35704f86208534878972b94cc4efb705d21fbb37f1c5260c84167b86b49a9b73baa6ec93600f740cb82297fea6a8a5f
6a5a43a892b734126049c3126766c76cbc0627183d0128d0a6ab16a20a2d03918c01abc2d02dff7aa831fc8fe6a6b3dfb684db0092944397df78636ee6338870
36c4116f9a051fed730a46b1bdc39835be878b6e599140f16fe3f21b4c53a1517cb74a42aa718623496864d36592806279aa42c4d749a673e0b297b5c2df9a63
1c462a375bb7e65a6b4af1729467a0aec50b48658027716c73313452c98a3a25af76dc9d535b3d7040558ed76e02ec7bdd0b4054336688ab0b616b973552c41a
885ddbc83e429784a6cc72232caaa36187dabb0de6883f5ae086a7f86f44057f6f5b2b5b002082b3905f117b746bc76a77b8fcd89751488e1863cf8dab4b06aa
795bea1541881271a7736463b5a999a1547977c0a381462c77a4d27ba0d06f173b78fcf0a297963b6dca9de99b4f8b5ac1fb6018f2876a203b1f2d791b5f9ccc
00f7133498b719c3456bc68ccb106ea1823c17698dfcf56e4f0ac57911be49a5bed6920c05a81c14db7f8ebb915bdbb5972c1d17755f32105e410ab9e0c3b833
a9172a6c3993c0b72d2989d1b29309f83df2f0903ae86c88a96afcc894afa02ba1574902c09932f58cd56c181b9c24d424aa79a860a664bb466400b48c585b08
203be54339224141573e275cbe0c365384a661da8c34f56214410c1be6bbc71d249546816491643720481f3ba68d15c1202d130c0d1679cbf41ea9cacf85a805
64cb7d7879bb87e9df1187c803cd6df251ad5dd2d78b0a697b84e353d66f0f493125ef390d2b81312ef927a4a916ac57c6de586dce0adfaa36b98a4de0ee5f73
2ad11a000400010002
```

## 2. Request

`POST https://api.example.com/v1/chat/completions` with the fields `authorization: Bearer sk-test`, `content-type: application/json`, and `date: Fri, 18 Dec 2026 00:00:00 GMT`, and the body `{"model":"tee/model","messages":[{"role":"user","content":"hi"}]}`, as indeterminate-length Binary HTTP:

**`request_bhttp`**

```text
0204504f53540568747470730f6170692e6578616d706c652e636f6d142f76312f636861742f636f6d706c6574696f6e730d617574686f72697a6174696f6e0e
42656172657220736b2d746573740c636f6e74656e742d74797065106170706c69636174696f6e2f6a736f6e04646174651d4672692c20313820446563203230
32362030303a30303a303020474d540040417b226d6f64656c223a227465652f6d6f64656c222c226d65737361676573223a5b7b22726f6c65223a2275736572
222c22636f6e74656e74223a226869227d5d7d0000
```

Sealed to the key as a `message/ohttp-chunked-req` body: the 7-byte header, the 1120-byte `enc`, then the chunks.

**`request_sealed`**

```text
2a647a00010002eefc09003d09d890a98193d981b011f7019571a333f671d8bb50cb6e0f46bf80979e0c1791a2891a5326ad19c47cd70f026573ad09a4fd1c7c
bc3695e9790322165fa68a4eb70fb77c01ad362f4a4847150e4a5b4061ea8aaffff88b9fd8c7eed4e74bb4c4a658435572c5053d03f0095ace31f325cf22070a
37943fd6af0e595cff8eea34b6f57aae6d6dff05b7f5d472234603b66435737d7e2e9a01f4f0370ce264d2bb6c42c66272f78a9ba44faceb100cdd69f36d0e7c
422f73f9b41b0b1a646a63757adf581b7cabb8eef0b9a520681a698b74caa130c6ec3ebae071d4a2e6121ea311bf0b6af75497a7e29d10da79c3d511cb78fa30
17c9a6063094ad85d8a599a07dcfaa072ebe98cd78777d561dba6efb1c2ae505bdef82a88ede18e97eedb805b2b7ab951da1420f2539eb5cadd983733e56d8f9
5b63d75bc65462046ca175a057ecf676e4460c6f844c85e693a58f5d698edf599c7d0a1dc435115e876499e79a5cb3ad421ea198abff6e09bc0e98800799953c
0998aef763570f907c6cffd646fd08b0926f7614c777aaa05a70a5fa22dda20f83ad5a5a9b403b485b6a1d0c525b02e5751593967f07c4e8c49386d0d7ba4aa9
90154e008274084e4af95db974920cc2991452659bdf007548b72d45bc7b0ad69c8a7549b80b5cc2e0441f4d664bc55ee95a354738ac27d9aca633427ba5e9d6
12234de8b3a0ccbf0f847a922590705306b89822e8672125681af0b907e77680bb9719c78d8c167a73e03263373af86a7d8c39a189a6f1bcbbac554086f49f96
f5318d97e15e7d6ec41fc67f2524d8d2a1243982c88c210c57a7a664d3ec0ffbb049dbc4fb88efef2fab1f2413211869f174c3b0a3757e94d3e80915194e12e0
830c0cca3ec2b1e8a6727ac4c8d6945ced89cafb61fa6b85a8d47b8c9bcf012049a7db0f80767bb3990bdba7a8a76be5b53e217ff7775dd31ffdd26e3427b0c7
ffef0f144e0e81e745bc328988450d33732bbc550cdbaeccbf6a2626b7de56b58681cd2d1c1194bc4d1befa2aa1214fe9455be4e011b10d257fccbe8e8199856
ccde51974cb82086921ea2e9d6b5de2bbfe20060077160b1331f173c80a35a708715b6edb30b999f20618513073c05c6f5c54511e43b705413170c51049ee8fe
07052e24d698b3d17206e5585cb3f300a9293043d271e54a1b2e0f68520feea07e17dff0b970385ef0eefc418d73d996ccd5c11f5d4b72192e5d622b174d8b48
007e7762890a5c389bb040beb810ce6d1c833eb30140185c1276b6d3f3e57979794631f491560fdace3f73ed54f1138c1cb41362c76928577556a0d575c094c4
5d4617b569074f41e2e2180518fe9a256f96a28c23d0528713443a5053f1d89a5b8ee4695bbc5b60e8c28851c036071a0aef4eab5a68416070356c176529a374
7e666d0005bb4bd3b150ef6ba71bcd78a69d878dca8e525e248e12aa248b333ad9f7d6bace3c11525dbb32ea479bb1d964c0d16a12fc3f5c7c1171af7245e63f
8cba41e7c2fe439f47078b0280eb2e758ca9392189cee1922d65c3d049ddfbbd79626d9d9deb4940e5c102246335e68c25e6ad78726bf588024cc0530bd7717b
46269ad6a8f80411d5d33798df91978689e3006bf1222849780fa020bfcbd5af3b82b5d223d197533b43017e342bb18f95a79e4ae206fc184e94cc2f682d648d
770ff2608c0fbec5297c2965dfc596db4f1697b2cb1cbee079a4b4716a0fcad5cfe1503ccdbc7510dde2f688f26ee84ef56dd3c0f00a00b46e323e2e8f9545ac
ad69b66d973830425b1af51ccc2504a8beb0defba1d81fb54e867360a7d795406e6befd1e7aeae796c7cf07148314f45fb51aec060da4717471b6ef45899ebdb
dc9f01db97c9bdbb424530604fca005b4d22158e96606a93165688c0ba67ab
```

The response secret this request's HPKE context exports:

**`response_secret`**

```text
5785cf9c39fbba0ab0bf6fb9445ba526be0ac401d1e32d4624beb1c993c7a539
```

## 3. Responses

Each is a `message/ohttp-chunked-res` body for the request in §2: the 32-byte response nonce, a chunk for the status and header section, one per body piece, one for the end of the message, and an empty final chunk.

Status 200, `content-type: application/json`, `x-receipt-id: rcpt-0001`, and the body:

```text
{"id":"chatcmpl-1","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}]}
```

**`response_json`**

```text
f4dd15cb9ef06e41588cf9bb1250d77bbf3bd9f624ffbfa54f8757191b4b8fe240495ff2a994ae77c8d8fcaae1b0b238034f46196706b3be617cbccb743e7e31
9f166c2f1c7e7bbe950974e06afbf4dd32afb1becfb5e938760f113593b837ec6cfd0a8e04e67b5308ce26409df3043c00f53050fc91d31dd72f216ff3e3cca9
54033a3670452c13efe07d6f7cd8bf9f3bc9b7b72a1a89ad63d0a3fccc1108a3e4a558ae4ab8ec271f41d102184ac0e2da5644644d7cea9a1365f588c0e18ea7
a68fe2adb730e92fdb37861e42aa5886f180a635f22b0077d4c0ab124b850d6f4fca67bb438b2c0b6a9943f4d180caa418ea7396dca4219484c2f8e05af0f4bc
867ddc67ff3a1506c91f1200f13e94827667f6c4d94a446540fe20add300256714dd998b5891e4a924e2c9c63121
```

Status 200, `content-type: text/event-stream`, and the body:

```text
data: {"choices":[{"index":0,"delta":{"content":"hel"}}]}

data: {"choices":[{"index":0,"delta":{"content":"lo"}}]}

data: [DONE]
```

**`response_stream`**

```text
f54f3c6e4b34527136e4d872a5d42455b4d453d35c1ee4b5b149dbed2f23b2e8331487352b324edc87eecf80e836cad6ab0fc710308c63496cfc68b11b3ec2a9
b42b659a2327d29cd3259916a9acec13d8c42bcd404cac9fce1110caa12f999887eece33bed4d141406f69b1563285d1f1a152a2357e418009f1f93acd8da2aa
ef789d5ed53ea92866d32c4b3df3d8a0941ce93a446e6d78967acab43d0d590da716404b76b872da4df7579103d6a3ed0f056e1dbc4c46f874e7931184967850
2772c4b6d4c1764191f0c39a05960e4835e08c25096c5f3d49e53178f0fa6479e0ed37b3a3f1734d24ff200cee63a91fa79e1e9502ed9c04714606706b2721c7
aafd56aa8b914ba2bacc6a90ee5bf01265e2366afae5ae2ab988cfb80169465fa5db00900581034bb21278da2398a6f72a56fa
```

Status 400, `content-type: application/problem+json`, `date: Fri, 18 Dec 2026 00:10:00 GMT`, and the body:

```text
{"type":"https://iana.org/assignments/http-problem-types#date","title":"date field value outside of acceptable range"}
```

**`response_date`**

```text
634a9cae27778949516a3422b1225476d57aba416f47a75c32ae34327293e295405de8e3f9a61b0e433d51bd32f0fd4d050cc29b0bed603322387481b30d896e
9c9774282b773f8c99ac0dd0dd4cf1c4f64ff0fbe27358f3b2229aa51f6d6fef31ad32e1834033db3ed848c03dc7dde87659bd09440fb09e81a52a32fe6fa640
8886f2b90e45344aaf2f2d3fe666a926f69fb6ac4355fe171b4b81829245dbcfe5223022f194f93db18b95431aef1abebb1745d7b1d0ffb59f438e3e905b4e31
a2c3fb7edf2ae82476b04c0130051e8d578e1814d1eee337290ff3bb69cbe92160ec933d594906873bd9643c82de7000ed52cf40f840c61a60504b132fbeb932
8e78cb0d4a94a1d015126585a692775b31b2ae7fd16291cb5572f8ef006bdf3a999a8028500d227444a8051fea
```

Two variants of `response_stream` must fail. Without its final chunk, the client reports the response incomplete. With its second and third chunks swapped, the chunk now second fails authentication, since each chunk's nonce depends on its position.

## 4. Relay event stream

The [§5.2](ohttp-e2ee.md#52-response-stream) events a relay that holds the API key receives for `response_stream`. The decoded `chunk` values, concatenated, are `response_stream`.

**`relay_events`**

```text
data: {"chunk":"9U88bks0UnE25NhypdQkVbTUU9NcHuS1sUnb7S8jsugzFIc1KzJO3Ifuz4DoNsrWqw/HEDCMY0ls/GixGz7CqbQrZZojJ9Kc0yWZFqms7BPYxCvN","status":200,"request_id":"req-0001"}

data: {"chunk":"QEysn84REMqhL5mYh+7OM77U0UFAb2mxVjKF0fGhUqI1fkGACfH5Os2NoqrveJ1e1T6pKGbTLEs989iglBzpOkRubXiWesq0PQ1ZDacW"}

data: {"chunk":"QEt2uHLaTfdXkQPWo+0PBW4dvExG+HTnkxGElnhQJ3LEttTBdkGR8MOaBZYOSDXgjCUJbF89SeUxePD6ZHng7Tezo/FzTST/IAzuY6k="}

data: {"chunk":"H6eeHpUC7ZwEcUYGcGsnIceq/Vaqi5FLorrMapDuW/A="}

data: {"chunk":"EmXiNmr65a4quYjPuAFpRl+l2w=="}

data: {"chunk":"AJAFgQNLshJ42iOYpvcqVvo=","final":true}
```

