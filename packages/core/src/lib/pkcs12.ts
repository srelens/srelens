/**
 * PKCS#12 (.pfx) export of a TLS Secret's certificate chain and private key
 * (#1128), for the tools that want one file behind a passphrase: Windows/IIS,
 * Java keystores, browsers.
 *
 * Built in the page rather than on a host, so the desktop and the web build
 * the same file from the values `k8s.getSecret` already returned. `pkijs` and
 * `asn1js` are loaded with a dynamic `import()`, as `certificateRows` loads
 * `@peculiar/x509`, so they stay out of the main bundle.
 *
 * The layout is OpenSSL 3's default: the key in a PBES2 (PBKDF2-SHA256,
 * AES-256-CBC) shrouded bag, the certificates in a PBES2-encrypted bag, and a
 * SHA-256 MAC over the whole, 2048 iterations each.
 */

const KEY_BAG = "1.2.840.113549.1.12.10.1.2";
const CERT_BAG = "1.2.840.113549.1.12.10.1.3";
const RSA_ENCRYPTION = "1.2.840.113549.1.1.1";
const EC_PUBLIC_KEY = "1.2.840.10045.2.1";
const ITERATIONS = 2048;

/**
 * The DER bodies of every `label` block in a PEM text, in order. A forward
 * scan with `indexOf`, as `certificateBlocks` does: a lazy regex searches
 * the rest of the text again for every BEGIN without an END, which is
 * quadratic on a malformed key.
 */
function pemBlocks(pem: string, label: string): ArrayBuffer[] {
  const begin = `-----BEGIN ${label}-----`;
  const end = `-----END ${label}-----`;
  const blocks: ArrayBuffer[] = [];
  for (let from = 0; ; ) {
    const start = pem.indexOf(begin, from);
    if (start === -1) return blocks;
    const stop = pem.indexOf(end, start + begin.length);
    if (stop === -1) return blocks;
    const body = pem.slice(start + begin.length, stop).replace(/\s+/g, "");
    blocks.push(Uint8Array.from(atob(body), (ch) => ch.charCodeAt(0)).buffer);
    from = stop + end.length;
  }
}

/**
 * The private key as PKCS#8 `PrivateKeyInfo`, which is what a key bag holds.
 * A TLS Secret's `tls.key` is PKCS#8, PKCS#1 (RSA) or SEC1 (EC) depending on
 * what made it; the last two are wrapped, not re-encoded.
 */
async function toPkcs8(pem: string): Promise<ArrayBuffer> {
  const [pkcs8] = pemBlocks(pem, "PRIVATE KEY");
  if (pkcs8) return pkcs8;
  if (pemBlocks(pem, "ENCRYPTED PRIVATE KEY").length > 0) {
    throw new Error("The private key is encrypted, so it cannot be packed into a .pfx");
  }
  const asn1js = await import("asn1js");
  const wrap = (oid: string, params: InstanceType<typeof asn1js.BaseBlock>, inner: ArrayBuffer) =>
    new asn1js.Sequence({
      value: [
        new asn1js.Integer({ value: 0 }),
        new asn1js.Sequence({ value: [new asn1js.ObjectIdentifier({ value: oid }), params] }),
        new asn1js.OctetString({ valueHex: inner }),
      ],
    }).toBER(false);

  const [rsa] = pemBlocks(pem, "RSA PRIVATE KEY");
  if (rsa) return wrap(RSA_ENCRYPTION, new asn1js.Null(), rsa);

  const [ec] = pemBlocks(pem, "EC PRIVATE KEY");
  if (ec) {
    // SEC1 `ECPrivateKey` carries its curve in `[0] parameters`; PKCS#8 wants
    // it in the AlgorithmIdentifier instead.
    const parsed = asn1js.fromBER(ec).result as InstanceType<typeof asn1js.Sequence>;
    const tagged = parsed.valueBlock.value.find((b) => b.idBlock.tagClass === 3 && b.idBlock.tagNumber === 0) as
      | InstanceType<typeof asn1js.Constructed>
      | undefined;
    const curve = tagged?.valueBlock.value[0];
    if (!(curve instanceof asn1js.ObjectIdentifier)) throw new Error("The EC private key does not name its curve");
    return wrap(EC_PUBLIC_KEY, curve, ec);
  }
  throw new Error("tls.key holds no private key this export recognizes");
}

/** A `.pfx` holding every certificate in `certificatePem` and the key in `keyPem`, sealed with `password`. */
export async function buildPkcs12(certificatePem: string, keyPem: string, password: string): Promise<Uint8Array> {
  const pkijs = await import("pkijs");
  const certificates = pemBlocks(certificatePem, "CERTIFICATE").map((der) => pkijs.Certificate.fromBER(der));
  if (certificates.length === 0) throw new Error("tls.crt holds no certificate");
  const key = pkijs.PrivateKeyInfo.fromBER(await toPkcs8(keyPem));
  const secret = new TextEncoder().encode(password).buffer;
  const sealing = {
    password: secret,
    // pkijs draws the IV itself; its type asks for one anyway.
    contentEncryptionAlgorithm: { name: "AES-CBC", length: 256 } as unknown as import("pkijs").ContentEncryptionAlgorithm,
    hmacHashAlgorithm: "SHA-256",
    iterationCount: ITERATIONS,
  };

  const keyBag = new pkijs.PKCS8ShroudedKeyBag({ parsedValue: key });
  const pfx = new pkijs.PFX({
    parsedValue: {
      integrityMode: 0, // password-based MAC
      authenticatedSafe: new pkijs.AuthenticatedSafe({
        parsedValue: {
          safeContents: [
            {
              privacyMode: 0, // the bag itself is shrouded
              value: new pkijs.SafeContents({ safeBags: [new pkijs.SafeBag({ bagId: KEY_BAG, bagValue: keyBag })] }),
            },
            {
              privacyMode: 1, // password-encrypted
              value: new pkijs.SafeContents({
                safeBags: certificates.map(
                  (parsedValue) =>
                    new pkijs.SafeBag({ bagId: CERT_BAG, bagValue: new pkijs.CertBag({ parsedValue }) }),
                ),
              }),
            },
          ],
        },
      }),
    },
  });

  await keyBag.makeInternalValues(sealing);
  await pfx.parsedValue!.authenticatedSafe!.makeInternalValues({ safeContents: [{}, sealing] });
  await pfx.makeInternalValues({
    password: secret,
    iterations: ITERATIONS,
    pbkdf2HashAlgorithm: "SHA-256",
    hmacHashAlgorithm: "SHA-256",
  });
  return new Uint8Array(pfx.toSchema().toBER(false));
}
