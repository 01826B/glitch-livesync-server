import type {Request} from './api';

type Descriptor = Omit<PublicKeyCredentialDescriptor, 'id'> & {id: string};
interface Started {
  ceremony: string;
  options: {publicKey: {
    challenge: string;
    user?: {id: string};
    allowCredentials?: Descriptor[];
    excludeCredentials?: Descriptor[];
  }};
}

const decode = (value: string) => Uint8Array.from(atob(value.replace(/-/g, '+').replace(/_/g, '/')), c => c.charCodeAt(0));
const encode = (value: ArrayBuffer) => btoa(String.fromCharCode(...new Uint8Array(value))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
const decodeIds = (list?: Descriptor[]) => list?.map(item => ({...item, id: decode(item.id)}));

export async function passkey<T>(mode: 'register' | 'login', request: Request, body: object = {}): Promise<T> {
  if (!window.isSecureContext || !window.PublicKeyCredential || !navigator.credentials) {
    throw new Error('패스키를 지원하는 브라우저와 HTTPS 주소를 사용하세요.');
  }
  const started = await request<Started>(`passkeys/${mode}/begin`, body);
  const key = started.options.publicKey;
  const publicKey: object = {
    ...key,
    challenge: decode(key.challenge),
    ...(key.user && {user: {...key.user, id: decode(key.user.id)}}),
    ...(key.allowCredentials && {allowCredentials: decodeIds(key.allowCredentials)}),
    ...(key.excludeCredentials && {excludeCredentials: decodeIds(key.excludeCredentials)})
  };
  const options = {...started.options, publicKey};
  let result: PublicKeyCredential | null;
  try {
    result = await (mode === 'register'
      ? navigator.credentials.create(options as CredentialCreationOptions)
      : navigator.credentials.get(options as CredentialRequestOptions)) as PublicKeyCredential | null;
  } catch (error) {
    const name = (error as Error).name;
    if (name === 'NotAllowedError' || name === 'AbortError') throw new Error('인증을 취소했거나 시간이 만료되었습니다.');
    if (name === 'InvalidStateError') throw new Error('이미 등록된 패스키입니다.');
    throw new Error('패스키 인증을 완료하지 못했습니다.');
  }
  if (!result) throw new Error('패스키 인증을 완료하지 못했습니다.');
  const clientDataJSON = encode(result.response.clientDataJSON);
  let response: object;
  if (mode === 'register') {
    const attestation = result.response as AuthenticatorAttestationResponse;
    response = {
      clientDataJSON,
      attestationObject: encode(attestation.attestationObject),
      transports: attestation.getTransports?.() || []
    };
  } else {
    const assertion = result.response as AuthenticatorAssertionResponse;
    response = {
      clientDataJSON,
      authenticatorData: encode(assertion.authenticatorData),
      signature: encode(assertion.signature),
      userHandle: assertion.userHandle ? encode(assertion.userHandle) : null
    };
  }
  return request<T>(`passkeys/${mode}/finish`, {ceremony: started.ceremony, credential: {
    id: result.id, rawId: encode(result.rawId), type: result.type,
    authenticatorAttachment: result.authenticatorAttachment,
    clientExtensionResults: result.getClientExtensionResults(), response
  }});
}
