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
| OHTTP key identifier | `0x28`, the first byte of SHA-256 of the public key |
| Suite | KEM `0x647a`, KDF `0x0001`, AEAD `0x0002` |

The 1225-byte key configuration is the keyset entry's `public_key`. In `application/ohttp-keys` it follows its 2-byte length, `04c9`.

**`key_config`**

```text
28647aec4baed4686e93b458bc3897f2f81ba7420b683c4c7526bf06935fe16a59a63a5498d969df3a0e2ae755560c87996900095aadf2290b84188f22dab386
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
28647a00010002c2c03c1ee44060539f6af68a46f8549bf37ecb681d9a27c3bbd846f53fa67952bf0890cc85258a8c611eb290d7a56864bae3532ff75c069df9
960b074c9e308337adcdaaad9737a6a6ac31893485ce0dd97dd8b1beab37e54be64c8e4da18a2a40748c12502c0b36e8322087003b2ee0233392963be2895a00
c01bc0a3f914dc586ab7af85c5f317f66dc14125c9c163e34bba710b5f209f6e36359e9c885d1d35bcf77a35e867a4762743b509585075e988e3f0e7232a8312
ef56dd440648cc6a10d163f92c74bf49bdebdb32c75b1b174a3fa3f52034dae0003454d92ff24154010508a0c59db9852b8d61d93ceafc68d205374d957eeb7c
a63fda37b1184676d8635f9b7f4f35e58da733da841002ee76c753d228082940060d5bc5028ae85416461b3f8a8803632bd8f8e96611eccfa0018d3c95cc95b2
cc052119ec3b57a017b79503bb42419d537e4e2108407c8dceac8a0dd5ea1cab27829f28c96a0b000bfe79242d1ef2fab31b103c016d73681a384ac70e716e9d
061c1d3b0ad0633c37c360bfca052f5f4d35b172afc3748d14be6bd07069e96dc7c7ebebb391079b4af21b33c1fb7c6f640c9278a49ad39f11965c7bb1fb7871
3b6812f5f43807a846725018965afd2a6a705165386a93691a8dc69f1d52e57ebe8a29125864ae694426306c4f40b94c626bae9d0c65b426d6a67348ad5e2ebe
a71a9bdfb03b6006b7be4dbd1b4be8c63a9b046182a97a81b8b64319c6e080c83f7908aa082e3764610e40605a2c03c0d8dd9f17a57d906892975b007e430a8a
e25878bbcd15cd32e160038b71bc136b8305ee3148d400197932be8cba5da287f42b8b4e9062b76bde60006df96962daa3469a5303dd232720002205eaec04a4
bc42201e91a2c73b9651e455dfe6dda7d335ba18a9c6903091e8f4f83453cda56e96df43827def225596c1604231e4a21e78da2754c28edf4e7e0c7743370f55
14b19ed4fbb12befb28df2cfa5256d4bebbd2856196e667c4f4658783d6535dcc9b7790bcde3f56caeaa773c1276b0e34efb978934bb3491ba34dbc963868cd3
8bb183c44651e3b51ea49daeb5e6dca91b899f8382f8e54f385632c4d3009bd838b5b4f191e1d79f9c2135cce372aef0fbf63317d57f2f79892cdbc453376193
c2aefd3eb6805b88c3a4d1d189d65593d97aeb1a1fafb55d39f7f422e7507b389f66bfa23b6ccf5268923743dc77defe172168373d12c7147b14ba2beec3f88b
d7777d2e870ad4a15b641fed3000757944bd92fce0b5d2a3461de4c1e967ae4db18932168bb079890304aae30969440cd2254afcc18f4dd4d7f4feb350274dc7
e39d2f367ce84fb4bd73eb47b79314b8158445cd380f88e4636a1ade525e180e02568743c0a337a0ae0b8283ce58e54c492ec5d83ffa32e14380e602de543eaf
34cc2fb139f75d2b8f720d8e1db03c07a7bd834fb928b79717ce8a593179a9c5c3433ff19faaf39a364e7eecc60f91f320083e2163381d7b5a54bbdc6f533e8b
948c3c49acbeefc7423638c6924cd9faae4829d3abd61cda11275d189485d3f4c7ada30235260f40e56005fb961776317428193dc5df75970ab1b55e48d4cd44
cd2f174f3910b17ed4bb8b96418a1afdf3cfa19eda9fb539f25adea052f78c5adc2ecdc2f3e4cc96eefeda994459eb5e560b2562270965091f9aab4b693c0634
67ccff2558b0d9b104edeb121a398f37ea28151cfbac6653484a12f4986d241961f8df5da5e17046a0426890e9ddb32c6b773d6697da4f589e3c1cbc37f880aa
c91df367c2f88b1856ea1181c8ed0f6e06eb642743e446f623eeb67658d0d9a9a9ef1ffc5e6fa94e72dceda3251a2b6f01a2b46b68f5794451a77a14ac692156
95ff7206aeb28c796f0b253b9f66002a8034e432eee9e2b62596a00e4780f5
```

The response secret this request's HPKE context exports:

**`response_secret`**

```text
e1cb635fc79a663c9f34a437e3d1c2bc25bd960cc6fcafabc0a2dd54dfa2242e
```

## 3. Responses

Each is a `message/ohttp-chunked-res` body for the request in §2: the 32-byte response nonce, a chunk for the status and header section, one per body piece, one for the end of the message, and an empty final chunk.

Status 200, `content-type: application/json`, `x-receipt-id: rcpt-0001`, and the body:

```text
{"id":"chatcmpl-1","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}]}
```

**`response_json`**

```text
d56b682cfb6ff226b19b775b3b3d6639a4af367d4379e5e2c185af67a6747c4b4049935dceafcbb451fee9bd4bf83455eba5aacce68cdee5382a9dcb7bb992c4
0c46bb2beb033a1ad46f91c9238528f196327502506fafdc81d1b21714010afc522567bf3d3c6b80cf6214409d95c48a920cecdc1f2c34c8fd724c5e6806ccbf
9b02d116153c92e33ee3f88f5d46cb28383ad60264aa9db4de8470e509c62dc6a883a371302aeec668bda6928fed9ee1bf95fbeab336b1a88f67d0b9d520dc57
931101348c3c3045020baad1f917845acc028d48c49ccb37d3abd45aa70f53dc522865837255fa7ef55612c2484848dc2d027c4e4bd243dc3c354adf341aac38
35d68f7c87f686d10c9212be41be8f583345aa2ad9d4b4acd0c722435600e54a263522b12c0bcd55b08610e4af31
```

Status 200, `content-type: text/event-stream`, and the body:

```text
data: {"choices":[{"index":0,"delta":{"content":"hel"}}]}

data: {"choices":[{"index":0,"delta":{"content":"lo"}}]}

data: [DONE]
```

**`response_stream`**

```text
31695886633c58136f4887f35adf26ee23d20d571ae48bf887750ac298e4f09e33c6cf0e63b8b0f334139f778156ccd21d992cb947e3bce2bc6f336e93ba84f0
760c084fd74598289ac32fcb8ab1a53af1355f9f404c5fc9671ddd6570cb9247f253bdade0b53e6ca4262a981466c8a258a264780b899ab6517799bf65ebf5e8
71cd76f4ae9fb05ecaaf6aadb16907291f41a140c44ac53f2c3d544f6955af9f6735404b3f8e68c0683754d8cde29dc5e0948b016b6e608338a6134d375f3a79
07d5acb217800208aaf2000df441884b0fb8c3cc3745489ab38f160ee05f70c4a9d6d6d9242b86ce7963883b47e2fc1fea7688a3eee602acb14353f7516e2933
ed81c74478393ec81d31cdfbd8e4e6126b6c77362861d0a5cfbaaa13b74c602898a800cf0cc7e6895d9b6d903d3aab45814ab4
```

Status 400, `content-type: application/problem+json`, `date: Fri, 18 Dec 2026 00:10:00 GMT`, and the body:

```text
{"type":"https://iana.org/assignments/http-problem-types#date","title":"date field value outside of acceptable range"}
```

**`response_date`**

```text
c8340a8638b31d6216ab73836664fdd5f52d6dbe4a7bffe987902b19e004eb46405dd59810670840a5a2fcfa27c4a1ad9e716a6e6dd7247c0a9d88caa9c50665
d550e9f8993237cc5925f848802221d32ce0190f14ff59f42f1cb24aa991d9145c8b32fb52a95b076fd39a7aa31e475e340c7f5c1aa78a7912adf35ec2366140
88137a7b315942ad806bbba85bddbb40946052dc4f4162ab964c0b0a55239cd248bee43830c348131d7b98566dd7a704005e3cabbeb6b69e428c1ede3d3662bb
5de11fd5bdf9a9adc9947dbca41151d3e186660288f211ff822700f8b0d35bfe0fb46091108b80061ff83b71785ebc0f4ff13073681c7580880824830cd1ab2f
ec479a5367515eb5851215751387e17a2f121d9c6b0537c9d4e3d47900ec5909a214eb095203179a1724a72d24
```

Two variants of `response_stream` must fail. Without its final chunk, the client reports the response incomplete. With its second and third chunks swapped, the chunk now second fails authentication, since each chunk's nonce depends on its position.

## 4. Relay event stream

The [§5.2](ohttp-e2ee.md#52-response-stream) events a relay that holds the API key receives for `response_stream`. The decoded `chunk` values, concatenated, are `response_stream`.

**`relay_events`**

```text
data: {"chunk":"MWlYhmM8WBNvSIfzWt8m7iPSDVca5Iv4h3UKwpjk8J4zxs8OY7iw8zQTn3eBVszSHZksuUfjvOK8bzNuk7qE8HYMCE/XRZgomsMvy4qxpTrxNV+f","status":200,"request_id":"req-0001"}

data: {"chunk":"QExfyWcd3WVwy5JH8lO9reC1PmykJiqYFGbIoliiZHgLiZq2UXeZv2Xr9ehxzXb0rp+wXsqvaq2xaQcpH0GhQMRKxT8sPVRPaVWvn2c1"}

data: {"chunk":"QEs/jmjAaDdU2M3incXglIsBa25ggzimE003Xzp5B9WssheAAgiq8gAN9EGISw+4w8w3RUias48WDuBfcMSp1tbZJCuGznljiDtH4vw="}

data: {"chunk":"H+p2iKPu5gKssUNT91FuKTPtgcdEeDk+yB0xzfvY5OY="}

data: {"chunk":"EmtsdzYoYdClz7qqE7dMYCiYqA=="}

data: {"chunk":"AM8Mx+aJXZttkD06q0WBSrQ=","final":true}
```

