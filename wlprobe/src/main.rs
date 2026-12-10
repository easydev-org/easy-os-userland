use wayland::client::Connection;
use wayland::session::{Session, OutEvent};
use wayland::compositor::Framebuffer;
use wayland::wire::Stream;
fn main(){
  let mut px=vec![0u32;64*64];
  let fb=Framebuffer::new(64,64,64,&mut px).unwrap();
  let mut s=Session::new(fb);
  let mut c=Connection::new();
  c.get_registry();
  c.bind(1,b"wl_compositor\0",4);
  c.bind(2,b"wl_shm\0",1);
  c.bind(5,b"xdg_wm_base\0",5);
  let surf=c.create_surface();
  c.get_xdg_surface(surf);
  c.get_toplevel();
  c.set_title(b"easy-demo\0");
  c.set_app_id(b"org.easy.demo\0");
  c.create_pool(0,32*32*4);
  let buf=c.create_buffer(0,32,32,128,1);
  c.attach(buf,0,0);
  c.damage(0,0,32,32);
  c.commit();
  let mut bytes=Vec::new();
  c.flush(|w| for x in w { bytes.extend_from_slice(&x.to_ne_bytes()); });
  let mut st=Stream::new(&bytes);
  let mut i=0;
  while let Some(f)=st.next_frame(){
    let op = f[4] as u16 | ((f[5] as u16)<<8);
    match s.handle(f){
      Some(OutEvent::ProtocolError)=>{ println!("MSG {} opcode {} -> ProtocolError", i, op); },
      other=>{ println!("MSG {} opcode {} -> ok={}", i, op, other.is_some()); }
    }
    i+=1;
  }
}
