fn main(){
 let buf=std::fs::read("/tmp/zonetest.bin").unwrap();
 let r=manifest::parse(&buf, |s| println!("svc {} zone {}", String::from_utf8_lossy(s.name), String::from_utf8_lossy(s.zone)));
 println!("svc parse {:?}", r);
 let r2=manifest::parse_zones(&buf, |z| println!("zone {} cfg={} mgr={}", String::from_utf8_lossy(z.name), String::from_utf8_lossy(z.cfg_path), String::from_utf8_lossy(z.manager)));
 println!("zones parse {:?}", r2);
}
