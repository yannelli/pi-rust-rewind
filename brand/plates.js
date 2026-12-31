'use strict';
// Orthographic ray casting in plate space. All dimensions are in pixels.
const canvas = document.querySelector('canvas');
const ctx = canvas.getContext('2d');
const W = canvas.width, H = canvas.height;
const {abs, max, min, sqrt, exp, sin, cos, floor} = Math;
const clamp = v => max(0,min(1,v));
const bell = v => exp(-v*v);
const yaw=.865, pitch=.335, roll=.019;
const cy=cos(yaw), sy=sin(yaw), cp=cos(pitch), sp=sin(pitch);
const cr=cos(roll), sr=sin(roll);
const dx=-sy, dy=sp*cy, dz=cp*cy;
const thick=35, bevel=6.5, step=58;
const scale=16.6, ox=138, oy=458;

// Round each corner, then sample the outline's signed distance on a grid.
function profile(vertices){
  const points=[];
  function toward(a,b,r){
    const t=r/Math.hypot(a[0]-b[0],a[1]-b[1]);
    return [a[0]+(b[0]-a[0])*t,a[1]+(b[1]-a[1])*t];
  }
  const vs=vertices.map(([x,y,r])=>[x*scale,y*scale,r]);
  for(let i=0;i<vs.length;i++){
    const v=vs[i], a=toward(v,vs[(i+vs.length-1)%vs.length],v[2]), b=toward(v,vs[(i+1)%vs.length],v[2]);
    for(let j=0;j<=12;j++){
      const t=j/12,s=1-t;
      points.push([s*s*a[0]+2*s*t*v[0]+t*t*b[0],s*s*a[1]+2*s*t*v[1]+t*t*b[1]]);
    }
  }
  const edges=points.map(([x,y],i)=>{
    const [X,Y]=points[(i+1)%points.length],u=X-x,v=Y-y;
    return {x,y,u,v,Y,len:1/(u*u+v*v)};
  });
  const w=820,h=960,L=70,T=480,df=new Float32Array(w*h);
  for(let j=0;j<h;j++){
    const y=j-T;
    const row=edges.filter(e=>min(e.y,e.Y)<=y+85 && max(e.y,e.Y)>=y-85);
    for(let i=0;i<w;i++){
      const x=i-L;
      let inside=false,d2=85*85;
      for(const e of row){
        const a=x-e.x,b=y-e.y;
        if((y<e.y)!=(y<e.Y) && a<b*e.u/e.v)inside=!inside;
        const t=clamp((a*e.u+b*e.v)*e.len);
        const p=a-t*e.u,q=b-t*e.v;
        d2=min(d2,p*p+q*q);
      }
      df[j*w+i]=(inside?-1:1)*sqrt(d2);
    }
  }
  return (x,y)=>{
    x+=L;y+=T;
    if(x<0 || x>=w-1 || y<0 || y>=h-1)return 85;
    const i=floor(x),j=floor(y),k=j*w+i;
    x-=i;y-=j;
    return (df[k]*(1-x)+df[k+1]*x)*(1-y)+(df[k+w]*(1-x)+df[k+w+1]*x)*y;
  };
}
const left=profile([[0,0,55],[17,-24,21],[32,-24,37],[15,0,36],[32,24,37],[17,24,21]]);
const prompt=profile([[0,0,55],[17,-24,21],[32,-24,37],[15,0,36],[23.5,12,19],[40,12,14],[40,24,14],[17,24,21]]);
const stack=Array.from({length:23},(_,i)=>({z:i===0?0:355+(i-1)*step,shape:i===0?left:prompt}));
const rgb=[0,0,0];
function shade(i,x,y,z,nx,ny,nz){
  const depth=stack[i].z+z;
  const angle=max(0,-nx*dx-ny*dy-nz*dz);
  const rx=dx+2*angle*nx,ry=dy+2*angle*ny,rz=dz+2*angle*nz;
  const u=rx+x*.00081+depth*.00026, v=ry+y*.00123-depth*.00019;
  const top=bell((v+.85)*5.5)*(.12+1.5*bell((u-.32)*3.25));
  const strip=bell((u+.75+v*.32)*10)*bell((v+.35)*2.1);
  const side=bell((u-.98-v*.31)*8)*bell(v*.97);
  const back=bell((v-.62-u*.2)*8)*bell((depth-750)*.0062)*clamp(nx);
  const bounce=bell((v-.85)*6)*bell((u+.4)*1.1);
  const key=clamp(-nx*.4-ny*.73-nz*.55);
  const fill=clamp(nx*.76-ny*.35-nz*.28);
  const lift=clamp((380-y)/760);
  let light=.028+(.24+1.17*lift)*key+.28*fill+.12*lift;
  let refl=(2.8*top+2.2*strip+2.4*side+.72*bounce+1.2*back+.006)*(1+3*(1-angle)**4);
  const booth=bell((depth-618+.83*y)*.0063);
  let contact=1;
  if(i>1){
    const d=stack[i-1].shape(x,y);
    const gap=step-thick+z;
    contact=.05+.95*clamp(1+d/(gap*.97));
    light*=contact*(.56+.84*booth);
    refl*=contact*contact*(.29+1.55*booth);
  }
  const fade=1-.5*clamp(depth/1200);
  if(i===0){
    const rim=clamp(1+nz);
    const warm=bell((y+90)*.005)*rim;
    light*=1-.47*rim;
    rgb[0]=1.53*light+.94*refl+.18*rim+.32*warm;
    rgb[1]=1.19*light+.91*refl+.036*rim+.057*warm;
    rgb[2]=.945*light+.87*refl+.007*rim;
  } else {
    const rim=clamp(1+nz);
    rgb[0]=fade*(2.2*light+refl*1.75+.15*rim*contact);
    rgb[1]=fade*(.171*light+.55*refl+.006*rim*contact);
    rgb[2]=fade*(.031*light+.23*refl+.001*rim*contact);
  }
}
function trace(X,Y){
  const px=(X-ox)*cr+(Y-oy)*sr, py=(Y-oy)*cr-(X-ox)*sr;
  const u=px/cy-py*sy*sp/(cy*cp),v=py/cp;
  for(let i=0;i<stack.length;i++){
    const plate=stack[i],z0=plate.z;
    const a=u+dx*z0/dz,b=v+dy*z0/dz;
    if(a<0)return false;
    if(a>736 || b < -415 || b>404)continue;
    const shape=plate.shape;
    let t=0;
    for(let j=0;j<76;j++){
      const x=a+t*dx,y=b+t*dy,z=t*dz;
      const d=shape(x,y)+bevel,h=abs(z-thick/2)-thick/2+bevel;
      const f=max(0,d),g=max(0,h),l=sqrt(f*f+g*g);
      const distance=l+min(0,max(d,h))-bevel;
      if(distance<.04){
        let nx=0,ny=0,nz=-1;
        if(f>0){
          const gx=shape(x+1.4,y)-shape(x-1.4,y),gy=shape(x,y+1.4)-shape(x,y-1.4);
          const m=f/(l*sqrt(gx*gx+gy*gy));
          nx=gx*m;ny=gy*m;nz=(z<thick/2?-1:1)*g/l;
        }
        shade(i,x,y,z,nx,ny,nz);
        return true;
      }
      t+=distance;
      if(t*dz>thick+.01)break;
    }
  }
  return false;
}
const frame=ctx.createImageData(W,H);
const curve=c=>255*sqrt(c/(.83+.66*c));
let seed=0x18278;
function noise(){seed=(1664525*seed+1013904223)>>>0;return seed/4294967296-.5}
for(let y=0;y<H;y++)for(let x=0;x<W;x++){
  let r=0,g=0,b=0,hits=0;
  for(const p of [[.375,.125],[.875,.375],[.625,.875],[.125,.625]]){
    if(trace(x+p[0],y+p[1])){
      r+=rgb[0];g+=rgb[1];b+=rgb[2];hits++;
    }
  }
  if(hits){
    const k=4*(y*W+x),grain=(noise()+noise())*4;
    frame.data[k]=curve(r/hits)+grain;
    frame.data[k+1]=curve(g/hits)+grain;
    frame.data[k+2]=curve(b/hits)+grain;
    frame.data[k+3]=255*hits/4;
  }
}
ctx.putImageData(frame,0,0);
