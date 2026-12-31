/* Leonida Bay. Original generative artwork, with separate shoreline and palm
 * textures. The shader animates only water and wind. No remote images or fonts. */
(() => {
  "use strict";

  // Zenith, sky, mid, low, horizon, sun, cloud, haze, distant, near, shadow, surf.
  const skies = {
    obsidian: ["#433758","#b46476","#f68b62","#ffaf57","#ffdc8e","#fffee2","#60344b","#ffca83","#b96655","#432b43","#100f20","#573752"],
    leonida:  ["#442555","#b73e6c","#ff6253","#ff974b","#ffc884","#ffffce","#682249","#ff9664","#c64650","#4c1e3a","#150d21","#723144"],
    vice:     ["#1a104d","#5a2a9e","#c744a2","#ff6290","#ffa582","#ffefbf","#36206c","#ff83cd","#9e428b","#3d195a","#0c0924","#2d2166"],
    ocean:    ["#072951","#1467a3","#4db5cc","#8ee2db","#ffe6ab","#fffde8","#234c87","#9be7ee","#6696a5","#184965","#06172a","#126188"],
    crimson:  ["#271226","#7f2442","#ee394d","#ff6959","#ffba7b","#fffccd","#54182f","#ffa582","#a42f45","#401c32","#110d18","#5e203a"],
    daylight: ["#5898c8","#9ac7dd","#ffd1ac","#ffe1af","#fff2ca","#fffef1","#9297b9","#fff6bb","#bd9386","#545375","#1d2537","#6496ac"],
  };
  const TAU = Math.PI * 2;
  const glslVertex = String.raw`
    attribute vec2 position;
    varying vec2 uv;
    void main() {
      uv = vec2(position.x * 0.5 + 0.5, 0.5 - position.y * 0.5);
      gl_Position = vec4(position, 0., 1.);
    }
  `;
  const glslFragment = String.raw`
    precision highp float;
    uniform sampler2D city;
    uniform sampler2D coast;
    uniform float time;
    uniform vec2 size;
    varying vec2 uv;
    float hash(vec2 p) {
      vec3 q = fract(p.xyx * vec3(.1031, .1030, .0973));
      q += dot(q, q.yzx + 33.33);
      return fract((q.x + q.y) * q.z);
    }
    void main() {
      vec2 p = uv;
      if (p.y > .686) {
        float d = (p.y - .686) / .314;
        float z = 38. / (d + .21);
        float x = (p.x-.7)*size.x/size.y;
        float a = sin(z*.79 + 16.*x + time*1.7);
        float b = sin(z*1.85 - 33.*x - time*2.15 + a);
        float c = sin(z*2.55 + 61.*x + time*1.23 + b*.7);
        p.x += d * (a*2.3 + b*3.5 + c*1.4) / size.x;
        p.y += (.00046*a + .0018*b + .001*c) * smoothstep(0.,.24,d);
      }
      vec3 base = texture2D(city, p).rgb;
      // Rooted trunks. A high-frequency ripple at the tips of the pinnae
      // rides on a much slower bend through the whole crown.
      vec2 q = uv;
      float h = max(.0, 1.-q.y);
      float wind = sin(5.2*q.x + time*.89) + .42*sin(q.y*12. - time*1.53 + q.x*26.);
      q.x += (wind*1.05*h*h + .22*h*sin(q.x*50.-time*1.8)) / size.x;
      q.y += (wind*.55*h + h*.44*sin(q.x*41.+time*1.25+q.y*10.)) / size.y;
      vec4 front = texture2D(coast,q);
      vec3 color = base * (1. - front.a) + front.rgb;
      float grain = (hash(floor(gl_FragCoord.xy)) - .5) * .031;
      gl_FragColor = vec4(color + grain, 1.);
    }
  `;

  function layer(w,h,scale) {
    const el = typeof document==="undefined" ? new OffscreenCanvas(1,1) : document.createElement("canvas");
    el.width = Math.round(w*scale);
    el.height = Math.round(h*scale);
    const ctx = el.getContext("2d");
    ctx.scale(scale,scale);
    return ctx;
  }

  function gradient(ctx, y, end, stops) {
    const g = ctx.createLinearGradient(0,y,0,end);
    for (const [where,color] of stops) g.addColorStop(where,color);
    return g;
  }

  function glow(c,x,y,r,tint,alpha=1) {
    const g=c.createRadialGradient(x,y,0,x,y,r);
    g.addColorStop(0,tint);
    g.addColorStop(.38,tint+"7c");
    g.addColorStop(1,tint+"00");
    c.save();
    c.globalAlpha*=alpha;
    c.fillStyle=g;
    c.fillRect(x-r,y-r,2*r,2*r);
    c.restore();
  }

  function shape(c,color,points) {
    c.fillStyle=color;
    c.beginPath();
    for (let i=0;i<points.length;i+=2) c.lineTo(points[i],points[i+1]);
    c.closePath();
    c.fill();
  }

  function line(c,color,w,points) {
    c.lineWidth=w;
    c.strokeStyle=color;
    c.beginPath();
    for (let i=0;i<points.length;i+=2) c.lineTo(points[i],points[i+1]);
    c.stroke();
  }

  function disc(c,x,y,r,fill) {
    c.fillStyle=fill;
    c.beginPath();
    c.arc(x,y,r,0,TAU);
    c.fill();
  }

  function paint(theme,aspect,scale) {
    let seed=180777;
    function rand() {
      seed=(Math.imul(seed,1664525)+1013904223)>>>0;
      return seed/4294967296;
    }
    const [top,upper,pink,amber,horizon,sun,cloud,haze,far,tower,shadow,sea]=skies[theme] || skies.obsidian;
    const neon = theme==="vice" || theme==="ocean";
    const lamp=neon?"#79fff1":"#ffd393";
    const H=360, W=Math.round(aspect*H);
    const scene=layer(W,H,scale), front=layer(W,H,scale);
    const shore=247, sx=W*.701,sy=151,sr=56;
    const c=scene;
    c.fillStyle=gradient(c,0,shore,[[0,top],[.28,upper],[.52,pink],[.79,amber],[1,horizon]]);
    c.fillRect(0,0,W,shore+1);
    glow(c,sx,sy,Math.max(300,W*.34),amber,.8);
    glow(c,sx,sy,202,horizon,.78);
    glow(c,sx,sy,95,sun,.68);
    disc(c,sx,sy,sr,gradient(c,sy-sr,sy+sr,[[0,sun],[.72,sun],[1,horizon]]));

    // Broken stratus banks. Correlated octaves keep the silhouettes ragged
    // without producing hard-edged polygonal puffs.
    function cloudBank(x,y,width,depth,opacity,slope,bright=false) {
      const n=Math.max(8,Math.ceil(width/1.9));
      const sections = [5,12,25,52,117].map(count=>Array.from({length:count+2},rand));
      const points=[];
      for(let j=0;j<=n;j++){
        const t=j/n;
        let f=0;
        for (const [k,noise] of sections.entries()) {
          const u=t*(noise.length-2);
          const i=u|0, z=u-i;
          f+= (noise[i]+(noise[i+1]-noise[i])*z*z*(3-2*z)) * (.65**k);
        }
        const dy=(t-.5)*slope;
        const m=Math.pow(Math.max(0,Math.sin(t*Math.PI)),.72);
        const h=depth*m*(.22+Math.max(0,f-.8)*.93);
        points.push(x+t*width,y+dy-h);
      }
      for(let j=n;j>=0;j--){
        const t=j/n;
        points.push(x+t*width,y+(t-.5)*slope+depth*(.02*rand()+.04*Math.sin(14*t)));
      }
      c.save();
      c.globalAlpha=opacity;
      shape(c,bright?haze:gradient(c,y-depth*1.4,y+1,[[0,top],[.72,cloud],[1,pink]]),points);
      c.restore();
    }
    for(let i=0;i<76;i++){
      const x=W*rand()-100,y=rand()*192+2;
      const w=18+rand()*260;
      const thick=2+rand()*Math.pow(1-y/240,1.9)*23;
      cloudBank(x,y,w,thick,.08+rand()*.27,(x/W-.65)*w*.19,i%4===0);
    }
    cloudBank(W*.24,68,W*.42,48,.45,-18);
    cloudBank(W*.75,82,W*.43,54,.52,32);
    cloudBank(sx-173,179,165,4,.65,-.8);
    cloudBank(sx-21,186,177,3.5,.57,1);
    for(let i=0;i<40;i++){
      cloudBank(W*(rand()*.72+.16),191+rand()*42,rand()*111+70,rand()*12+1,.2,1);
    }

    // Separate clusters recede into haze. Each tower has its own floor rhythm,
    // sun-facing edge, setback, roof, mechanical plant and occasional antenna.
    function building(x,y,w,h,color,detail=1,style=0) {
      const r=x+w, roof=y-h, side=Math.ceil(w*(.16+rand()*.26));
      const litLeft=x>sx;
      const edge=litLeft ? x:r-side;
      const facade=litLeft?x+side:x;
      c.fillStyle=color;
      c.fillRect(x,roof,w,h);
      if(style===1){
        c.fillRect(x+w*.12,roof-h*.053,w*.76,h*.06);
        c.fillRect(x+w*.23,roof-h*.086,w*.54,h*.092);
      } else if(style===2) {
        shape(c,color,[x,roof+.4,r,roof+.4,litLeft?r:x,roof-h*.1]);
      } else {
        c.fillRect(x+w*.23,roof-1-h*.04,w*(.23+rand()*.4),h*.05+1);
      }
      if(h>63 && rand()>.35) {
        const a=x+w*.42;
        const tip=roof-h*(.08+rand()*.1);
        c.fillRect(a,tip,.84,roof-tip);
        c.fillRect(a+1.8,tip+3,.55,roof-tip-2);
        disc(c,a+.42,tip,.83,lamp);
      }
      if(!detail) return;
      c.save();
      c.globalAlpha*=.3;
      c.fillStyle=gradient(c,roof,y,[[0,haze],[.66,far],[1,tower]]);
      c.fillRect(edge,roof,side,h);
      c.restore();
      c.fillStyle=haze+"99";
      c.fillRect(litLeft?x:r-.64,roof,.64,h);
      if(detail<2)return;
      const floors=2.45+rand()*2.2;
      const cols=Math.max(1,Math.round((w-side)/3.1));
      const pitch=(w-side-1)/cols;
      const ribs=style===1 || rand()>.63;
      for(let a=roof+2;a<y-2;a+=floors){
        c.fillStyle=shadow+"61";
        c.fillRect(facade,a,w-side,.65);
        if(!ribs || style===1) {
          c.fillStyle=far+"71";
          c.fillRect(x-.6,a-.65,w+1.2,.7);
          c.fillStyle=horizon+"5e";
          c.fillRect(edge,a-.6,side,.7);
        }
        for(let j=0;j<cols;j++) {
          const prob=rand();
          if(prob<.52)continue;
          c.fillStyle=prob>.89?lamp+"dd":prob>.81?pink+"b0":far+"5b";
          c.fillRect(facade+.7+j*pitch,a+.4,pitch*.62,1.25);
        }
        c.fillStyle=lamp+(rand()>.68?"8a":"30");
        c.fillRect(edge+.5,a+.45,Math.max(1,side-1),1);
      }
      if(ribs) {
        c.fillStyle=shadow+"91";
        for(let j=1;j<cols;j+=2)c.fillRect(facade+j*pitch,roof,.85,h);
      }
    }

    const bell=(value,center,radius)=>Math.exp(-(((value-center)/radius)**2));
    for(let band=0;band<3;band++){
      c.save();
      c.globalAlpha=[.35,.63,.96][band];
      for(let x=0;x<W;){
        const t=x/W;
        const strength=.14+.81*bell(t,.537-band*.028,.1)+.45*bell(t,.832+band*.023,.071)+.28*bell(t,.33,.072);
        const w=5+rand()*(8+band*6);
        const h=4+(.19+rand()*.89)*strength*(100+band*3);
        building(x,shore-4,w,h,[far,far,tower][band],band,Math.floor(rand()*3));
        x+=w*(.75+rand()*.65);
      }
      c.restore();
      if(band===1)glow(c,sx,shore-34,205,horizon,.46);
    }
    for(const [pct,w,h,s] of [[.352,23,111,2],[.375,32,83,0],[.422,21,114,1],
      [.46,25,97,0],[.489,37,150,1],[.513,23,133,2],[.541,25,91,0],
      [.563,19,115,1],[.594,20,75,2],[.623,15,46,0],[.795,16,47,0],
      [.814,24,76,1],[.857,29,101,2],[.875,24,87,0],[.93,31,139,1]]){
      building(pct*W-w*.48,shore-1,w,h,tower,2,s);
    }
    glow(c,sx,shore-9,137,amber,.8);
    // Low art-deco waterfront hotels and marinas.
    for (let x=0;x<W;){
      const w=7+rand()*27;
      const near=Math.abs(x-sx)/W;
      building(x,shore,w,3+(rand()**2)*Math.min(35,near*194),near<.11?far:shadow,1,1);
      x+=w*(.7+rand());
    }
    for(let i=0;i<350;i++) {
      const x=W*rand(),y=shore-2-rand()*3;
      const h=(rand()**2)*10+1;
      const color=Math.abs(x-sx)>.115*W?shadow:tower;
      disc(c,x,y,rand()*2.7+1,color);
      if(i%3===1) {
        line(c,color,.68,[x,y,x+.8,y-h]);
        for(let k=0;k<5;k++){
          const angle=rand()*3.8-.52;
          line(c,color,.88,[x+.8,y-h,x+.8+Math.cos(angle)*h*.28,y-h-Math.sin(angle)*h*.3]);
        }
      }
    }
    c.fillStyle=tower;
    c.fillRect(0,shore-3,W,4);
    for(let i=0;i<420;i++){
      const x=W*rand();
      c.fillStyle=rand()>.68?sun:lamp+"ae";
      c.fillRect(x,shore-4-rand()*3,rand()*2.3+.5,.9);
    }

    // The causeway, with slightly crowned road deck, lamps, paired piers
    // and discrete pools of reflected light.
    function bridgeY(x) {return shore-8-15*bell(x/W,.734,.071);}
    const bridgeBegin=W*.555, bridgeEnd=W*.873;
    for(let x=bridgeBegin;x<bridgeEnd;x+=27) {
      const y=bridgeY(x),next=bridgeY(x+27);
      line(c,tower,3.5,[x-.3,y,x+27.3,next]);
      line(c,haze,1.05,[x,y-2,x+27,next-2]);
      shape(c,tower,[x-6,y,x-1.5,y+6,x-1.5,shore+1,x+1.5,shore+1,x+1.5,y+6,x+6,y]);
      line(c,tower,.75,[x,y,x,y-7,x+2,y-8]);
      disc(c,x+2,y-8,.96,sun);
      if(rand()>.42)line(c,sun,1.1,[x+9,y-1,x+11,y-1]);
    }
    glow(c,sx,sy+33,135,horizon,.38);
    // A few distant terns at different angles.
    for(const [x,y,z,a] of [[.579,67,1.12,-.17],[.605,80,.78,.19],[.637,66,.58,-.22],[.622,94,.51,.23],[.778,133,.46,-.16]]){
      c.save();c.translate(x*W,y);c.rotate(a);c.scale(z,z);
      c.fillStyle=tower;c.beginPath();c.moveTo(-10,-4);
      c.quadraticCurveTo(-4,-4,0,.55);c.quadraticCurveTo(2.8,-4,9,-3);
      c.quadraticCurveTo(4,-2,0,2.4);c.quadraticCurveTo(-5,-2.6,-10,-4);c.fill();c.restore();
    }

    // Reflect the painted skyline in increasingly broad horizontal wavelets.
    // This texture also serves as the still scene on devices without WebGL.
    const h=H-shore, density=c.canvas.height/H;
    c.save();
    c.beginPath();c.rect(0,shore,W,h);c.clip();
    c.fillStyle=gradient(c,shore,H,[[0,far],[.25,sea],[1,tower]]);
    c.fillRect(0,shore,W,h);
    for(let dy=0;dy<h;){
      const t=dy/h,thickness=.45+rand()*(.65+t*1.3);
      const src=shore-1-dy*1.24-(rand()-.4)*Math.min(dy,8+t*16);
      const dx=(rand()-.5)*(4+31*t);
      c.globalAlpha=.76-.52*t;
      c.drawImage(c.canvas,0,src*density,W*density,1.8*density,dx,shore+dy,W,thickness+.58);
      dy+=thickness;
    }
    c.globalAlpha=1;
    c.fillStyle=gradient(c,shore,H,[[0,shadow+"0c"],[.5,sea+"2e"],[1,shadow+"cb"]]);
    c.fillRect(0,shore,W,h);
    for(let i=0;i<Math.round(W*3.3);i++) {
      const x=rand()*W, t=rand(), y=shore+t*h;
      const light=rand()>.51;
      const v=light?(rand()>.65?haze:pink):shadow;
      c.globalAlpha=(light?.49:.74)*rand()*(1-.32*t);
      const k=rand()**2*(7+t*26)+1;
      const amplitude=rand()*(.5+t*1.6);
      shape(c,v,[x-k*.51,y,x-k*.14,y-amplitude*.5,x+k*.49,y+.34,x+k*.08,y+amplitude*.5]);
    }
    c.globalAlpha=1;
    glow(c,sx,shore,119,amber,.48);
    for(let i=0;i<1060;i++){
      const t=rand()**1.7;
      const x=sx+(rand()+rand()+rand()-1.5)*(22+t*83);
      const y=shore+h*t;
      c.globalAlpha=(.33+rand()*.65)*(1-.71*t);
      const w=(rand()**2)*(14+t*25)+.65;
      c.fillStyle=rand()>.5?sun:horizon;
      c.fillRect(x-w*.5,y,w,.3+rand()*(1.3+t));
    }
    c.restore();

    // A sloop anchored just beyond the causeway.
    function sail(x,y,z) {
      c.save();c.translate(x,y);c.scale(z,z);
      line(c,shadow,.9,[0,-36,0,1]);
      shape(c,shadow,[-20,-3,16,-3,11,1,-13,1]);
      shape(c,tower,[-15,-6,-1,-33,-1,-6]);
      shape(c,far,[2,-29,2,-6,12,-6]);
      line(c,horizon,.72,[2,-28,12,-6]);
      line(c,shadow,.6,[-19,-2,0,-35,15,-2]);
      disc(c,0,-35,.7,sun);
      for(let k=0;k<6;k++)line(c,shadow+"87",.8,[-10+rand()*10,k*1.7+2,10-rand()*8,k*1.7+2]);
      c.restore();
    }
    sail(W*.789,shore+19,.94);
    sail(W*.632,shore+9,.42);

    // Palms are tapered quadratic stems with individual tapered, hanging
    // leaflets. Fronds overlap in different depths, like cut paper.
    function palm(g,bx,by,x,y,r,col) {
      const bend=(x-bx)*.19;
      g.fillStyle=col;
      g.beginPath();
      g.moveTo(bx-r*.081,by);
      g.quadraticCurveTo(bx+bend-r*.048,y+(by-y)*.43,x-r*.032,y);
      g.lineTo(x+r*.032,y);
      g.quadraticCurveTo(bx+bend+r*.048,y+(by-y)*.43,bx+r*.08,by);
      g.fill();
      disc(g,x,y,r*.068,col);
      const orientations = [[-1,.63,-.12,.57],[1,.57,-.14,.71],[-1,.9,-.54,.51],[1,.87,-.58,.42],
        [-1,1.1,-.66,-.04],[1,1,-.64,-.13],[-1,.83,-.74,-.56],[1,.82,-.76,-.5],
        [-1,.36,-.75,-.74],[1,.37,-.94,-.87],[-1,.36,.07,.74],[1,.29,.08,.7]];
      for(const [dir,width,arch,ey] of orientations) {
        const w=r*width*dir*(.83+.32*rand());
        const vx=x+w*.44,vy=y+arch*r*(.69+rand()*.53);
        const endX=x+w,endY=y+r*(ey+rand()*.33-.14);
        g.strokeStyle=col;
        g.fillStyle=col;
        g.beginPath();g.moveTo(x,y-r*.018);g.quadraticCurveTo(vx,vy-r*.008,endX,endY);
        g.quadraticCurveTo(vx,vy+r*.008,x,y+r*.018);g.fill();
        const count=r>50?36:19;
        for(let i=1;i<count;i++){
          const t=(i+.28*rand())/count,u=1-t;
          const px=x*u*u+2*vx*u*t+endX*t*t;
          const py=y*u*u+2*vy*u*t+endY*t*t;
          const slopeY=(vy-y)*u+(endY-vy)*t;
          const angle=Math.atan2(slopeY,Math.abs((vx-x)*u+(endX-vx)*t))*.64;
          const len=r*(.24+.09*rand())*Math.pow(Math.sin(t*Math.PI),.78)*(.64+rand()*.63);
          for(const side of [1,-1]){
            if(rand()<.077)continue;
            const a=angle+side*(.57+rand()*.35)*u+.22;
            const dl=side===1?len:len*(.51+rand()*.45);
            const dx=dir*dl*Math.cos(a), dy=dl*(Math.sin(a)+.29);
            const off=side*r*(.011+rand()*.022)*(1-.64*t);
            g.beginPath();g.moveTo(px,py);
            g.quadraticCurveTo(px+dx*.66,py+dy*.28+off,px+dx,py+dy);
            g.quadraticCurveTo(px+dx*.67,py+dy*.32-off*.43,px+dir*1.05,py+.25);
            g.fill();
          }
        }
      }
    }

    const sh=front;
    const first=shadow;
    palm(sh,W*.848,H+20,W*.834,shore-46,48,tower);
    palm(sh,W*.925,H+33,W*.956,shore-91,78,tower);
    palm(sh,W*.015,H+21,W*.078,118,104,tower);
    for(let i=0;i<120;i++){
      const t=rand();
      const x=W*(.69+.37*t);
      const y=H+9-70*t*t-rand()*13*t;
      disc(sh,x,y,5+rand()*14*t,rand()>.5?tower:first);
    }
    shape(sh,first,[W*.688,H,W*.79,H-9,W*.941,H-38,W,H-55,W,H]);
    palm(sh,W*.934,H+21,W*.892,77,Math.min(123,W*.146),first);
    palm(sh,W*1.012,H+11,W*.964,173,94,first);
    palm(sh,W*1.055,H*.9,W*1.014,-10,158,first);
    palm(sh,-.04*W,H,W*.05,-8,149,first);
    palm(sh,.045*W,H+10,W*.113,171,74,first);

    // Coastal scrub and sharp saw-palmetto leaves along the nearest shore.
    function scrub(x,y,r) {
      for(let i=0;i<29;i++){
        const a=rand()*3.15, w=(.27+rand()*.91)*r;
        const dx=Math.cos(a)*w, dy=Math.sin(a)*w;
        sh.fillStyle=shadow;sh.beginPath();sh.moveTo(x-1,y+5);
        sh.quadraticCurveTo(x+dx*.27,y-dy*.94,x+dx,y-dy);
        sh.quadraticCurveTo(x+dx*.48,y-dy*.9,x+1,y+5);sh.fill();
      }
    }
    for(let i=0;i<55;i++) {
      const t=rand();
      scrub(W*(.745+.291*t),H+5-58*t*t,8+rand()*(14+32*t));
      scrub(W*rand()*.346,H+6,10+rand()*25);
    }
    scrub(W*.93,H+6,88);
    scrub(W*.985,H-22,98);
    return [scene.canvas,front.canvas];
  }

  // This same local script doubles as a worker. Only the textures cross the
  // thread boundary. The WebGL context and the animation stay in the window.
  if(typeof document==="undefined"){
    self.onmessage=({data})=>{
      const images=paint(data.theme,data.aspect,data.scale).map(layer=>layer.transferToImageBitmap());
      self.postMessage({key:data.key,images},images);
    };
    return;
  }
  const sceneSource=document.currentScript?.src;

  function shader(gl,type,source) {
    const part=gl.createShader(type);
    gl.shaderSource(part,source);
    gl.compileShader(part);
    if (!gl.getShaderParameter(part,gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(part));
    return part;
  }

  const controller={
    gl:null, prog:null, rafId:0, activeTab:"play", gameRunning:false, windowFocused:document.hasFocus(),
    reducedMotion:false, paused:false, dirty:true, elapsed:0, lastDraw:0, nextDraw:0, layers:null,

    init(canvas) {
      if(!canvas) return;
      this.canvas=canvas;
      this.still=document.createElement("canvas");
      this.still.className=canvas.className;
      this.still.setAttribute("aria-hidden","true");
      this.still.hidden=true;
      canvas.after(this.still);
      this.motion=matchMedia("(prefers-reduced-motion: reduce)");
      this.reducedMotion=this.motion.matches;
      try {this.paused=localStorage.getItem("solstice_still")==="1";}catch{}
      this.motion.addEventListener("change",e=>{
        this.reducedMotion=e.matches;
        this.syncPlayback(true);
      });
      this.button=document.getElementById("scene-motion");
      this.button?.addEventListener("click",()=>{
        this.paused=!this.paused;
        try{localStorage.setItem("solstice_still",this.paused?"1":"0");}catch{}
        this.syncPlayback();
      });
      canvas.addEventListener("webglcontextlost",e=>{
        e.preventDefault();
        this.gl=null;
        this.syncPlayback(true);
      });
      canvas.addEventListener("webglcontextrestored",()=>{
        this.initGL();
        this.dirty=true;
        this.syncPlayback(true);
      });
      this.initGL();
      document.addEventListener("visibilitychange",()=>this.syncPlayback(!document.hidden));
      window.addEventListener("focus",()=>{this.windowFocused=true;this.syncPlayback(this.dirty);});
      window.addEventListener("blur",()=>{this.windowFocused=false;this.cancelPaint();this.syncPlayback();});
      this.resizeObserver=new ResizeObserver(()=>{
        if (!canvas.clientWidth || this.activeTab!=="play")return;
        if(this.lastSize===this.sizeKey())return;
        this.dirty=true;
        clearTimeout(this.resizeTimer);
        this.resizeTimer=setTimeout(()=>this.syncPlayback(true),85);
      });
      this.resizeObserver.observe(canvas);
      this.syncPlayback(true);
    },

    initGL() {
      try{
        const gl=this.canvas.getContext("webgl",{
          alpha:false,antialias:false,depth:false,stencil:false,powerPreference:"low-power",
        });
        if(!gl)return;
        const prog=gl.createProgram();
        for(const [type,src] of [[gl.VERTEX_SHADER,glslVertex],[gl.FRAGMENT_SHADER,glslFragment]]) {
          const part=shader(gl,type,src);
          gl.attachShader(prog,part);
          gl.deleteShader(part);
        }
        gl.linkProgram(prog);
        if(!gl.getProgramParameter(prog,gl.LINK_STATUS))throw new Error(gl.getProgramInfoLog(prog));
        gl.useProgram(prog);
        gl.bindBuffer(gl.ARRAY_BUFFER,gl.createBuffer());
        gl.bufferData(gl.ARRAY_BUFFER,new Float32Array([-1,-1,3,-1,-1,3]),gl.STATIC_DRAW);
        const attr=gl.getAttribLocation(prog,"position");
        gl.enableVertexAttribArray(attr);
        gl.vertexAttribPointer(attr,2,gl.FLOAT,false,0,0);
        gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL,true);
        this.textures=["city","coast"].map((name,i)=>{
          const texture=gl.createTexture();
          gl.activeTexture(gl.TEXTURE0+i);
          gl.bindTexture(gl.TEXTURE_2D,texture);
          for (const wrap of [gl.TEXTURE_WRAP_S,gl.TEXTURE_WRAP_T])gl.texParameteri(gl.TEXTURE_2D,wrap,gl.CLAMP_TO_EDGE);
          for (const filter of [gl.TEXTURE_MIN_FILTER,gl.TEXTURE_MAG_FILTER])gl.texParameteri(gl.TEXTURE_2D,filter,gl.LINEAR);
          gl.uniform1i(gl.getUniformLocation(prog,name),i);
          return texture;
        });
        this.time=gl.getUniformLocation(prog,"time");
        this.size=gl.getUniformLocation(prog,"size");
        this.gl=gl;this.prog=prog;
      }catch(err){
        console.warn("Still panorama enabled",err.message);
        this.gl=null;
      }
    },

    sizeKey() {return [this.canvas.clientWidth,this.canvas.clientHeight,devicePixelRatio].join("x");},

    cancelPaint(){
      clearTimeout(this.resizeTimer);
      this.worker?.terminate();
      this.worker=null;
      this.pending=null;
    },

    rebuild() {
      const {canvas}=this;
      if(!canvas.clientWidth || !canvas.clientHeight)return;
      const w=canvas.clientWidth,h=canvas.clientHeight;
      const ratio=Math.min(2,devicePixelRatio || 1,2400/w);
      const aspect=w/h;
      const scale=Math.min(2.25,3000/(360*aspect),Math.max(1.4,h*ratio*1.35/360));
      const theme=document.documentElement.dataset.theme;
      const size=this.sizeKey();
      const key=theme+"@"+size;
      if(this.pending===key)return;
      if(this.pending)this.cancelPaint();
      if(key===this.lastKey&&this.layers){
        this.upload(this.layers,{key,w,h,ratio,size});
        return;
      }
      const config={key,w,h,ratio,aspect,scale,theme,size};
      // Paint first launch once, so the window opens onto a complete scene.
      // A palette change or resize leaves that scene intact until the new
      // one is ready. Cancel obsolete work instead of queueing rapid changes.
      if(this.layers&&sceneSource&&window.Worker&&window.OffscreenCanvas&&!this.workerFailed){
        try{
          const worker=this.worker??=new Worker(sceneSource,{name:"Solstice scenery"});
          this.pending=key;
          worker.onmessage=({data})=>{
            if(data.key!==this.pending||worker!==this.worker||size!==this.sizeKey()){
              for(const image of data.images)image.close();
              if(worker===this.worker)this.pending=null;
              return;
            }
            this.pending=null;
            this.upload(data.images,config);
            this.drawOnce();
          };
          worker.onerror=event=>{
            event.preventDefault();
            if(worker!==this.worker)return;
            this.workerFailed=true;
            this.cancelPaint();
            this.syncPlayback(true);
          };
          worker.postMessage(config);
          return;
        }catch{
          this.workerFailed=true;
          this.cancelPaint();
        }
      }
      this.upload(paint(theme,aspect,scale),config);
    },

    upload(images,{key,w,h,ratio,size}) {
      const {canvas,gl,still}=this;
      if(this.layers&&this.layers!==images){
        for(const image of this.layers)image.close?.();
      }
      this.layers=images;
      this.lastKey=key;
      this.lastSize=size;
      this.dirty=false;
      if(!gl)return;
      if(canvas.width!==Math.round(w*ratio))canvas.width=Math.round(w*ratio);
      if(canvas.height!==Math.round(h*ratio))canvas.height=Math.round(h*ratio);
      gl.viewport(0,0,canvas.width,canvas.height);
      gl.uniform2f(this.size,w,h);
      this.layers.forEach((layer,i)=>{
        gl.activeTexture(gl.TEXTURE0+i);
        gl.bindTexture(gl.TEXTURE_2D,this.textures[i]);
        gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,gl.RGBA,gl.UNSIGNED_BYTE,layer);
      });
      still.hidden=true;
    },

    drawOnce(){
      if(!this.layers)return;
      const {gl,still}=this;
      if(gl){
        gl.uniform1f(this.time,this.elapsed/1000);
        gl.drawArrays(gl.TRIANGLES,0,3);
      }else{
        still.width=this.layers[0].width;
        still.height=this.layers[0].height;
        const ctx=still.getContext("2d");
        for(const layer of this.layers)ctx.drawImage(layer,0,0);
        still.hidden=false;
      }
    },

    shouldAnimate() {
      return Boolean(this.gl && this.windowFocused && !document.hidden && this.activeTab==="play" &&
        !this.paused && !this.reducedMotion && !this.gameRunning);
    },

    tick(now){
      this.rafId=0;
      if(!this.shouldAnimate())return;
      // Carry the fractional frame remainder on 60, 120 and 165 Hz displays.
      if(now+.35>=this.nextDraw) {
        this.elapsed+=Math.min(80,now-this.lastDraw);
        this.lastDraw=now;
        this.nextDraw=Math.max(now+.5,this.nextDraw+1000/30);
        if(this.nextDraw-now<1)this.nextDraw=now+1000/30;
        this.drawOnce();
      }
      this.rafId=requestAnimationFrame(this.frame);
    },

    syncPlayback(redraw=false) {
      if(!this.canvas)return;
      if(this.button) {
        this.button.hidden=Boolean(!this.gl||this.reducedMotion||this.gameRunning);
        this.button.title=this.paused?"Resume scenery":"Pause scenery";
        this.button.setAttribute("aria-label",this.button.title);
        this.button.classList.toggle("paused",this.paused);
      }
      if(this.activeTab!=="play"||this.gameRunning||document.hidden){
        this.cancelPaint();
      }else if(redraw&&(this.windowFocused||!this.layers)){
        if(this.dirty||this.lastSize!==this.sizeKey())this.rebuild();
        this.drawOnce();
      }
      if(!this.shouldAnimate()) {
        if(this.rafId)cancelAnimationFrame(this.rafId);
        this.rafId=0;
      }else if(!this.rafId){
        this.lastDraw=performance.now();
        this.nextDraw=this.lastDraw+1000/30;
        this.frame??=now=>this.tick(now);
        this.rafId=requestAnimationFrame(this.frame);
      }
    },
    setActiveTab(tab) {
      this.activeTab=tab;
      this.syncPlayback(tab==="play");
    },
    setGameRunning(value){
      if(this.gameRunning===Boolean(value))return;
      this.gameRunning=Boolean(value);
      this.syncPlayback(!this.gameRunning);
    },
    refreshTheme(){
      if(!this.canvas)return;
      const key=document.documentElement.dataset.theme+"@"+this.sizeKey();
      if(key===this.lastKey){
        if(this.pending)this.cancelPaint();
        this.dirty=false;
        return;
      }
      this.dirty=true;
      this.syncPlayback(true);
    },
  };

  window.SolsticeLeonidaCanvas=controller;
})();
