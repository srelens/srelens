import { describe, it, expect } from "vitest";
import * as pkijs from "pkijs";
import { buildPkcs12 } from "./pkcs12";

// Keys and certificates generated with openssl only for these tests. They
// protect nothing and resemble no real credential.
const RSA_CERT = "-----BEGIN CERTIFICATE-----\nMIICGjCCAYOgAwIBAgIUN7MTOhGnZ52sh+9YDxeQ+cjgqsAwDQYJKoZIhvcNAQEL\nBQAwHzEdMBsGA1UEAwwUcGZ4LWZpeHR1cmUtcnNhLnRlc3QwHhcNMjYxMjE0MTIx\nOTI1WhcNMzYxMjExMTIxOTI1WjAfMR0wGwYDVQQDDBRwZngtZml4dHVyZS1yc2Eu\ndGVzdDCBnzANBgkqhkiG9w0BAQEFAAOBjQAwgYkCgYEAuSXY6JOOPzqc0Yeei0p6\nMQiUPUENjcLMjCbqUnAR8zWtfRXfLwZq7TGckXsAZVJOa+jtWAc9zbB3ArmljR+r\ngsAtNf12OKkng8l/HSJLUgwPyWxgBMVrmdvPKjFc7woG4e/BDWn4jbS6jiw36rAM\nUu/7Bn7gt6Bx6UGw+27BNaUCAwEAAaNTMFEwHQYDVR0OBBYEFOX/aiOK1cxvXMkC\na9OzSnTKjamVMB8GA1UdIwQYMBaAFOX/aiOK1cxvXMkCa9OzSnTKjamVMA8GA1Ud\nEwEB/wQFMAMBAf8wDQYJKoZIhvcNAQELBQADgYEAmoas2iFrTSkDFZgH+f7pIr+k\nHptakls8m+uQ16iXgBK0JSSFOzbKqt/mqMjiPiffbMLB19epU0bH/QgFLFV3K5GQ\nu4lqt6GTpyNY2ZaRB7Df8Llm8w/DYOtHFYCiC5ay3tpBllVAkO5sgGQjkoEfuUOS\nVElW9kzPmYq2jMndQhc=\n-----END CERTIFICATE-----\n";
const RSA_PKCS1_KEY = "-----BEGIN RSA PRIVATE KEY-----\nMIICXQIBAAKBgQC5Jdjok44/OpzRh56LSnoxCJQ9QQ2NwsyMJupScBHzNa19Fd8v\nBmrtMZyRewBlUk5r6O1YBz3NsHcCuaWNH6uCwC01/XY4qSeDyX8dIktSDA/JbGAE\nxWuZ288qMVzvCgbh78ENafiNtLqOLDfqsAxS7/sGfuC3oHHpQbD7bsE1pQIDAQAB\nAoGAeIm+ZPSj2GBldjhwLMkpMkEemZ5/n3piRyCSz2btGMUqlNQngGsSNChngYNt\n54klSzXTR8s3HnGzmY+Zy34B3zsQddDms8Z20+LE+4S9yxqeBwzNNu4hLNw2rnV4\npJhnwP7iQKx5aGe6jcNufyrXMIdbCS9dfOEUkXo8ZBACcIECQQDnhPCS+k57Qd7C\nu3gTuNapgIiTPfAreu7ridUHR+ZXEkKVv5M/kZAIHbCkvEovsnw+KjAI9vdOfUO4\nHbhZeJnFAkEAzLmqbdKp/aRNlFugugNS8ufZwgy6bpV03VmHzZYWKaN29kqC5CX7\nbfGIos+nF+I0EAYN2ACV6kF6ivxr4uxKYQJAcYWPDRKtPuTqnKOd2lXM9CoxTbmW\nNUu/MUFRcpN/z3wFqDXattXiQQiF4BDvc3naUAURrqOiWhs0BGiWR1DKXQJBAL5k\nqUhrk+YsqG2h7U8xCjKXRt/94GA5pK66td6Ph1sACAGzeBlf7X3pE+5+eeJvX4XL\na5KHsORkMugRKvCmWeECQQDJVsXbNTSmTNGFA6bo5+Su7nznAu6UrOLTF9Wx8RmQ\nRpHAHg6Cf48B3X4tkJg0ofBd4pJaBpRO9YuwUZtx4fKV\n-----END RSA PRIVATE KEY-----\n";
const RSA_PKCS8_KEY = "-----BEGIN PRIVATE KEY-----\nMIICdwIBADANBgkqhkiG9w0BAQEFAASCAmEwggJdAgEAAoGBALkl2OiTjj86nNGH\nnotKejEIlD1BDY3CzIwm6lJwEfM1rX0V3y8Gau0xnJF7AGVSTmvo7VgHPc2wdwK5\npY0fq4LALTX9djipJ4PJfx0iS1IMD8lsYATFa5nbzyoxXO8KBuHvwQ1p+I20uo4s\nN+qwDFLv+wZ+4LegcelBsPtuwTWlAgMBAAECgYB4ib5k9KPYYGV2OHAsySkyQR6Z\nnn+femJHIJLPZu0YxSqU1CeAaxI0KGeBg23niSVLNdNHyzcecbOZj5nLfgHfOxB1\n0OazxnbT4sT7hL3LGp4HDM027iEs3DaudXikmGfA/uJArHloZ7qNw25/Ktcwh1sJ\nL1184RSRejxkEAJwgQJBAOeE8JL6TntB3sK7eBO41qmAiJM98Ct67uuJ1QdH5lcS\nQpW/kz+RkAgdsKS8Si+yfD4qMAj29059Q7gduFl4mcUCQQDMuapt0qn9pE2UW6C6\nA1Ly59nCDLpulXTdWYfNlhYpo3b2SoLkJftt8Yiiz6cX4jQQBg3YAJXqQXqK/Gvi\n7EphAkBxhY8NEq0+5Oqco53aVcz0KjFNuZY1S78xQVFyk3/PfAWoNdq21eJBCIXg\nEO9zedpQBRGuo6JaGzQEaJZHUMpdAkEAvmSpSGuT5iyobaHtTzEKMpdG3/3gYDmk\nrrq13o+HWwAIAbN4GV/tfekT7n554m9fhctrkoew5GQy6BEq8KZZ4QJBAMlWxds1\nNKZM0YUDpujn5K7ufOcC7pSs4tMX1bHxGZBGkcAeDoJ/jwHdfi2QmDSh8F3ikloG\nlE71i7BRm3Hh8pU=\n-----END PRIVATE KEY-----\n";
const EC_CERT = "-----BEGIN CERTIFICATE-----\nMIIBijCCATGgAwIBAgIUdamBdY/EKgkfWk6KWlyS+LcakC8wCgYIKoZIzj0EAwIw\nGzEZMBcGA1UEAwwQcGZ4LWZpeHR1cmUudGVzdDAeFw0yNjEyMTQxMjE5MjVaFw0z\nNjEyMTExMjE5MjVaMBsxGTAXBgNVBAMMEHBmeC1maXh0dXJlLnRlc3QwWTATBgcq\nhkjOPQIBBggqhkjOPQMBBwNCAASUSCiuhj/ji3GY0t/egl8K2ZViZ2UZMX9N/uDY\nJU0Bat+kvoT/kqr4erJQ2Scdhrhx+zI4/Z1ps1xSLYD1CmIXo1MwUTAdBgNVHQ4E\nFgQUu60owSZL361aikPsUN+ZU9ii888wHwYDVR0jBBgwFoAUu60owSZL361aikPs\nUN+ZU9ii888wDwYDVR0TAQH/BAUwAwEB/zAKBggqhkjOPQQDAgNHADBEAiA01tgA\nXPNj4bEyy7fQKHuA24ufRtRxVIw7zLZ6dyIt6gIgVuGMo7t/sNYMPVf5DV/ipe0n\nvSFDtNliLP2FzFNrrnM=\n-----END CERTIFICATE-----\n";
const EC_SEC1_KEY = "-----BEGIN EC PRIVATE KEY-----\nMHcCAQEEIMpPfbj/PqMe03IqpJcwuCbqFW4oDdj9Mr5wq7c2OZ+QoAoGCCqGSM49\nAwEHoUQDQgAElEgoroY/44txmNLf3oJfCtmVYmdlGTF/Tf7g2CVNAWrfpL6E/5Kq\n+HqyUNknHYa4cfsyOP2dabNcUi2A9QpiFw==\n-----END EC PRIVATE KEY-----\n";
const ENCRYPTED_KEY = "-----BEGIN ENCRYPTED PRIVATE KEY-----\nMIIC5TBfBgkqhkiG9w0BBQ0wUjAxBgkqhkiG9w0BBQwwJAQQ7pn7Weky19Hy1MyC\n0JPvKgICCAAwDAYIKoZIhvcNAgkFADAdBglghkgBZQMEASoEEKXE6wpoxotSf25J\nagPoPR8EggKAYkREcrjPEVc7QX62hcyfRUp0kkn1sqSwX9ZqTpm1m/O8nCILNCTd\niS6/C7DFrFB/9o9C1UlCvRBqJS6uvp2uNyOfx7r1nNoWltQO3PHsX09OmUo3jBBK\nF6Gz9Re/cSb9pSfGNhZ4bnV238EKRym1iGYdp4O7t5pyT51PVUHS1gTCBP2llyeY\ngwETMUCmLPSH33PRORr/7lZTswX3V64rh86m8fl0k+xLqTCXH88hrsJm2dfrarFN\npdCXvyNcLfpYxzYqOEd03RhFa3xWnh0Q8HTC7uOh8/1PUYEeifgT2pd5XuhZUe/+\nZyUFPWOqyOb2L0CRipjfMxdsWF85RGY59hmmiUVS+WQzIWnCGJtwPPaXncbK3QyV\nsahZHXzVslF1hBMUy+Ff5KYAiYvTUfGW+mc5g/FudTIm+1D9loU6SoCyW8c+z9+H\nz6Ksl0Svq/bxGpbQGKtuhmU0BK5Utu0N2pexYUyri2cMeL2xfNounikUBwagNwU9\n0W+MSL06DX7AgIXuSIX4hFvXALyELqKHhzGvGkZNWc1xjO0luynbSRYk8CC8T8Ft\nZBoHRlsnkCLantDV+ELOfkU6lEk0qrCGaSWgVZf6/VKMYTmIbxMtOgzeJg8brPoQ\nZmT03cQFKTd0W/wLTCtoCcnvXrTi2lm2cJFpC31tdufQ8/Cu8jjIEcc4d1MLLv9L\n1/IX3DampdZyJfL6fAU8svl4GNdz7NQ8xaCFtukkCaSM1uw36hdRTiv7ZcpYcT99\nb+eoTlRSLc+Y6noxKkxOs8qFPRzOBVOVtw46BSDyBCu1FcgFR7DKhgfx5G2sdTP/\np7E3mUloLNhTNAyg7ndDK7GGNnZi/fBPrQ==\n-----END ENCRYPTED PRIVATE KEY-----\n";

const PASSWORD = "fixture-passphrase";

function der(pem: string): ArrayBuffer {
  const body = pem.replace(/-----[^-]+-----/g, "").replace(/\s+/g, "");
  return Uint8Array.from(atob(body), (c) => c.charCodeAt(0)).buffer;
}

/** Open a PFX the way a reader would: check the MAC with the password, decrypt
 *  every bag, and return the certificates and the PKCS#8 key inside. */
async function open(pfxBytes: Uint8Array, password: string) {
  const pass = new TextEncoder().encode(password).buffer;
  const pfx = pkijs.PFX.fromBER(pfxBytes.slice().buffer);
  await pfx.parseInternalValues({ password: pass, checkIntegrity: true });
  const safe = pfx.parsedValue!.authenticatedSafe!;
  await safe.parseInternalValues({ safeContents: safe.safeContents.map(() => ({ password: pass })) });
  const certs: pkijs.Certificate[] = [];
  let key: ArrayBuffer | undefined;
  for (const contents of safe.parsedValue!.safeContents) {
    for (const bag of contents.value.safeBags) {
      if (bag.bagValue instanceof pkijs.PKCS8ShroudedKeyBag) {
        await bag.bagValue.parseInternalValues({ password: pass });
        key = bag.bagValue.parsedValue!.toSchema().toBER(false);
      } else if (bag.bagValue instanceof pkijs.CertBag) {
        certs.push(bag.bagValue.parsedValue as pkijs.Certificate);
      }
    }
  }
  return { certs, key };
}

/** The key works and belongs to the certificate: sign with one, verify with the other. */
async function keyMatchesCert(pkcs8: ArrayBuffer, certPem: string, algorithm: RsaHashedImportParams | EcKeyImportParams) {
  const sign = algorithm.name === "ECDSA" ? { name: "ECDSA", hash: "SHA-256" } : algorithm;
  const priv = await crypto.subtle.importKey("pkcs8", pkcs8, algorithm, false, ["sign"]);
  const cert = pkijs.Certificate.fromBER(der(certPem));
  const spki = cert.subjectPublicKeyInfo.toSchema().toBER(false);
  const pub = await crypto.subtle.importKey("spki", spki, algorithm, false, ["verify"]);
  const data = new TextEncoder().encode("pfx round trip");
  const signature = await crypto.subtle.sign(sign, priv, data);
  return crypto.subtle.verify(sign, pub, signature, data);
}

const RSA = { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" };
const EC = { name: "ECDSA", namedCurve: "P-256" };

describe("buildPkcs12 (#1128)", () => {
  it("packs the certificate and a PKCS#8 key behind the password", async () => {
    const out = await open(await buildPkcs12(RSA_CERT, RSA_PKCS8_KEY, PASSWORD), PASSWORD);
    expect(out.certs).toHaveLength(1);
    expect(new Uint8Array(out.certs[0]!.toSchema().toBER(false))).toEqual(new Uint8Array(der(RSA_CERT)));
    expect(await keyMatchesCert(out.key!, RSA_CERT, RSA)).toBe(true);
  });

  it("converts a PKCS#1 RSA key, the format kubectl create secret tls often holds", async () => {
    const out = await open(await buildPkcs12(RSA_CERT, RSA_PKCS1_KEY, PASSWORD), PASSWORD);
    expect(await keyMatchesCert(out.key!, RSA_CERT, RSA)).toBe(true);
  });

  it("converts a SEC1 EC key", async () => {
    const out = await open(await buildPkcs12(EC_CERT, EC_SEC1_KEY, PASSWORD), PASSWORD);
    expect(await keyMatchesCert(out.key!, EC_CERT, EC)).toBe(true);
  });

  it("keeps every certificate of the chain", async () => {
    const out = await open(await buildPkcs12(RSA_CERT + EC_CERT, RSA_PKCS1_KEY, PASSWORD), PASSWORD);
    expect(out.certs).toHaveLength(2);
  });

  it("does not open with the wrong password", async () => {
    const pfx = await buildPkcs12(RSA_CERT, RSA_PKCS8_KEY, PASSWORD);
    await expect(open(pfx, "not-the-passphrase")).rejects.toThrow();
  });

  it("turns down a key of many unclosed headers in linear time, not quadratic", async () => {
    const junk = "-----BEGIN PRIVATE KEY-----\n".repeat(20000);
    const started = performance.now();
    await expect(buildPkcs12(RSA_CERT, junk, PASSWORD)).rejects.toThrow();
    expect(performance.now() - started).toBeLessThan(1000);
  });

  it("refuses an encrypted private key rather than packing it unreadable", async () => {
    await expect(buildPkcs12(RSA_CERT, ENCRYPTED_KEY, PASSWORD)).rejects.toThrow(/encrypted/i);
  });
});
