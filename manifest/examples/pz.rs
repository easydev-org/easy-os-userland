fn main(){
 let buf=std::fs::read("/tmp/zonereg/manifest.bin").unwrap();
 let r=manifest::parse(&buf, |s|{
   let w:Vec<String>=(0..s.wants.len()).filter_map(|i|s.wants.get(i).map(|x|String::from_utf8_lossy(x).to_string())).collect();
   let p:Vec<String>=(0..s.provides.len()).filter_map(|i|s.provides.get(i).map(|x|String::from_utf8_lossy(x).to_string())).collect();
   println!("name={} zone={} prov={:?} wants={:?}", String::from_utf8_lossy(s.name), String::from_utf8_lossy(s.zone), p, w);
 });
 println!("res={:?}", r);
}
