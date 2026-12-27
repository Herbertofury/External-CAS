"""Authenticated fixture frames; no game imports or live session."""
# SPDX-License-Identifier: GPL-3.0-or-later
import hashlib,hmac,io,struct,sys,unittest
from pathlib import Path
sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from external_cas_bridge.protocol import FrameCodec,ProtocolError,MAGIC,DOMAIN

SECRET=bytes([3])*32
NONCE=bytes([5])*16

def signed(payload,sequence=1):
 frame=MAGIC+struct.pack('>H',1)+NONCE+b'\0'+struct.pack('>QI',sequence,len(payload))+payload
 return frame+hmac.new(SECRET,DOMAIN+frame,hashlib.sha256).digest()

class ProtocolJsonTests(unittest.TestCase):
 def receiver(self):return FrameCodec(SECRET,NONCE,1,1024)
 def test_rejects_ambiguous_authenticated_json_without_advancing_sequence(self):
  for payload in (
   b'{"kind":"Pause","kind":"Disconnect"}',
   b'{"kind":"Pause","body":{"reason":"one","reason":"two"}}',
   b'{"kind":"Pause","body":{"reason":"one","r\\u0065ason":"two"}}',
   b'{"kind":"Pause","body":{"reason":1e999}}',
   b'{"kind":"Pause","body":{"reason":-1e999}}',
   b'{"kind":"Pause","body":{"reason":NaN}}',
   b'{"kind":"Pause","body":{"reason":Infinity}}',
   b'{"kind":"Pause","body":{"reason":"\xff"}}',
   b'{"kind":"Pause",}',
   b'{"kind":123}',
  ):
   with self.subTest(payload=payload):
    receiver=self.receiver()
    with self.assertRaises(ProtocolError):receiver.read(io.BytesIO(signed(payload)))
    self.assertEqual(receiver.received,0)
    self.assertEqual(receiver.read(io.BytesIO(signed(b'{"kind":"Disconnect"}'))),{'kind':'Disconnect'})
    self.assertEqual(receiver.received,1)

 def test_valid_unicode_and_finite_numeric_payloads_roundtrip(self):
  value={'kind':'Snapshot','body':{'finite':1e308,'negative':-1e308,'shift':0.125,'name':'Nord · 日本語','zero':-0.0}}
  sender=FrameCodec(SECRET,NONCE,0,1024);receiver=self.receiver()
  self.assertEqual(receiver.read(io.BytesIO(sender.encode(value))),value)
  with self.assertRaises(ProtocolError):receiver.read(io.BytesIO(signed(b'{"kind":"Disconnect"}')))
  self.assertEqual(receiver.received,1)
  self.assertEqual(receiver.read(io.BytesIO(sender.encode({'kind':'Disconnect'}))),{'kind':'Disconnect'})
  self.assertEqual(receiver.received,2)

if __name__=='__main__':unittest.main()
