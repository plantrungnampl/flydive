using System;using System.Collections.Generic;using System.Diagnostics;using System.IO;using System.Linq;using System.Runtime.InteropServices;using System.Text;using System.Threading;
using WF=System.Windows.Forms;using W=System.Windows;using WC=System.Windows.Controls;
static class P{
 [StructLayout(LayoutKind.Sequential)]public struct PT{public int x,y;}
 [StructLayout(LayoutKind.Sequential)]public struct RC{public int l,t,r,b;}
 [DllImport("user32")]static extern bool GetCursorPos(out PT p);
 [DllImport("user32")]static extern bool SetCursorPos(int x,int y);
 [DllImport("user32")]static extern IntPtr WindowFromPoint(PT p);
 [DllImport("user32")]static extern bool ScreenToClient(IntPtr h,ref PT p);
 [DllImport("user32")]static extern bool PostMessageW(IntPtr h,uint m,IntPtr w,IntPtr l);
 [DllImport("user32",CharSet=CharSet.Unicode)]static extern int GetClassNameW(IntPtr h,StringBuilder s,int n);
 [DllImport("user32",CharSet=CharSet.Unicode)]static extern int GetWindowTextW(IntPtr h,StringBuilder s,int n);
 [DllImport("user32")]static extern IntPtr GetAncestor(IntPtr h,uint f);
 [DllImport("user32")]static extern bool SetForegroundWindow(IntPtr h);
 [DllImport("user32")]static extern bool MoveWindow(IntPtr h,int x,int y,int w,int hh,bool r);
 [DllImport("user32")]static extern bool GetWindowRect(IntPtr h,out RC r);
 [DllImport("user32")]static extern uint GetWindowThreadProcessId(IntPtr h,out uint p);
 [DllImport("kernel32")]static extern uint GetCurrentThreadId();
 [DllImport("user32")]static extern bool AttachThreadInput(uint a,uint b,bool c);
 [DllImport("user32")]static extern bool SetKeyboardState(byte[] b);
 [DllImport("user32")]static extern bool GetKeyboardState(byte[] b);
 [DllImport("user32")]static extern void keybd_event(byte v,byte s,uint f,IntPtr e);
 [DllImport("user32",SetLastError=true)]static extern IntPtr CreateSyntheticPointerDevice(int type,uint n,int mode);
 [DllImport("user32",SetLastError=true)]static extern unsafe bool InjectSyntheticPointerInput(IntPtr d,void* p,uint n);
 [DllImport("user32")]static extern bool SetProcessDpiAwarenessContext(IntPtr c);
 static string Dir="result";
 static string Txt(IntPtr h){var s=new StringBuilder(1000);GetWindowTextW(h,s,1000);return s.ToString();}
 static string Cls(IntPtr h){var s=new StringBuilder(200);GetClassNameW(h,s,200);return s.ToString();}
 static void Log(string s){Console.WriteLine(s);File.AppendAllText(Dir+"/log.txt",s+"\n");}
 static IntPtr LP(int x,int y)=>(IntPtr)((y<<16)|(x&0xffff));

 // ---- ways
 interface Way{void Move(int x,int y,bool down);void Down(int x,int y,int b);void Up(int x,int y,int b);void Wheel(int x,int y,int d);void End();}
 class Post:Way{ protected IntPtr cap; bool attach; public Post(bool a){attach=a;}
  IntPtr T(int x,int y)=>cap!=IntPtr.Zero?cap:WindowFromPoint(new PT{x=x,y=y});
  void S(uint m,int w,int x,int y){var h=T(x,y);var p=new PT{x=x,y=y};ScreenToClient(h,ref p);PostMessageW(h,m,(IntPtr)w,LP(p.x,p.y));}
  void Key(IntPtr h,bool d,int b){if(!attach)return;uint q;uint t=GetWindowThreadProcessId(h,out q);uint me=GetCurrentThreadId();AttachThreadInput(me,t,true);var k=new byte[256];GetKeyboardState(k);k[b==0?1:2]=(byte)(d?0x80:0);SetKeyboardState(k);AttachThreadInput(me,t,false);}
  public void Move(int x,int y,bool d)=>S(0x200,d?1:0,x,y);
  public void Down(int x,int y,int b){var h=T(x,y);cap=h;Key(h,true,b);S(b==0?0x201u:0x204u,b==0?1:2,x,y);}
  public void Up(int x,int y,int b){S(b==0?0x202u:0x205u,0,x,y);Thread.Sleep(20);Key(cap,false,b);cap=IntPtr.Zero;}
  public void Wheel(int x,int y,int d){PostMessageW(T(x,y),0x20A,(IntPtr)((d*120)<<16),LP(x,y));}
  public void End(){} }
 class Synth:Way{ IntPtr dev;int type;bool err;uint frame; public Synth(int t){type=t;dev=CreateSyntheticPointerDevice(t,1,1);if(dev==IntPtr.Zero)Log("  device error "+Marshal.GetLastWin32Error());}
  unsafe void I(int x,int y,uint f,int b){byte* p=stackalloc byte[152];for(int i=0;i<152;i++)p[i]=0;
   // POINTER_TYPE_INFO: type@0, union@8. POINTER_INFO: type0 id4 frame8 flags12 src16 hwnd24 pix32 him40 pixraw48 himraw56 time64 hist68 input72 keys76 perf80 btn88 size96
   *(int*)p=type;byte* q=p+8;*(int*)q=type;*(int*)(q+4)=0;*(uint*)(q+12)=f;*(int*)(q+32)=x;*(int*)(q+36)=y;
   if(type==2){*(uint*)(q+100)=0x4|0x1;*(int*)(q+104)=x-2;*(int*)(q+108)=y-2;*(int*)(q+112)=x+2;*(int*)(q+116)=y+2;*(uint*)(q+140)=512;}
   else{*(uint*)(q+96)=(uint)(b==1?1:0);*(uint*)(q+100)=1;*(uint*)(q+104)=(f&4)!=0?512u:0u;}
   if(!InjectSyntheticPointerInput(dev,p,1)&&!err){err=true;Log("  inject error "+Marshal.GetLastWin32Error()+" flags "+f.ToString("x"));}}
  // INRANGE 2 INCONTACT 4 DOWN 0x10000 UPDATE 0x20000 UP 0x40000
  public void Move(int x,int y,bool d){if(d)I(x,y,0x20006,0);else if(type==3)I(x,y,0x20002,0);}
  public void Down(int x,int y,int b){I(x,y,0x10006,b);if(type==2&&b==1)for(int i=0;i<12;i++){Thread.Sleep(100);I(x,y,0x20006,b);}}
  public void Up(int x,int y,int b)=>I(x,y,type==3?0x40002u:0x40000u,b);
  public void Wheel(int x,int y,int d){}
  public void End(){if(type==3)I(0,0,0x20000,0);} }
 [StructLayout(LayoutKind.Sequential)]struct MI{public int dx,dy;public uint data,flags,time;public IntPtr extra;}
 [StructLayout(LayoutKind.Sequential)]struct IN{public int type;public MI mi;}
 [DllImport("user32")]static extern uint SendInput(uint n,IN[] i,int c);
 class Real:Way{void F(uint f,uint d=0)=>SendInput(1,new[]{new IN{type=0,mi=new MI{flags=f,data=d}}},Marshal.SizeOf<IN>());
  public void Move(int x,int y,bool d)=>SetCursorPos(x,y);public void Down(int x,int y,int b){SetCursorPos(x,y);F(b==0?2u:8u);}public void Up(int x,int y,int b)=>F(b==0?4u:16u);
  public void Wheel(int x,int y,int d){SetCursorPos(x,y);F(0x800,(uint)(d*120));}public void End(){}}

 static void Click(Way w,int x,int y,int b=0,int n=1){w.Move(x-3,y-3,false);Thread.Sleep(20);w.Move(x,y,false);Thread.Sleep(30);for(int i=0;i<n;i++){w.Down(x,y,b);Thread.Sleep(25);w.Up(x,y,b);Thread.Sleep(50);}}
 static void Drag(Way w,int x,int y,int x2,int y2){w.Move(x,y,false);Thread.Sleep(30);w.Down(x,y,0);Thread.Sleep(20);for(int i=1;i<=12;i++){w.Move(x+(x2-x)*i/12,y+(y2-y)*i/12,true);Thread.Sleep(15);}w.Up(x2,y2,0);}
 static volatile bool stop;static List<string> path=new();
 static string Seen(){lock(path){var s=string.Join(" ",path.Take(6))+(path.Count>6?" +"+(path.Count-6):"");path.Clear();return s;}}
 static void Watch(){PT l;GetCursorPos(out l);while(!stop){PT p;GetCursorPos(out p);if(p.x!=l.x||p.y!=l.y){lock(path)path.Add(p.x+","+p.y);l=p;}Thread.Sleep(0);}}
 static void Shot(string n){using var b=new System.Drawing.Bitmap(WF.SystemInformation.VirtualScreen.Width,WF.SystemInformation.VirtualScreen.Height);using(var g=System.Drawing.Graphics.FromImage(b))g.CopyFromScreen(0,0,0,0,b.Size);b.Save(Dir+"/"+n+".png");}
 static System.Drawing.Bitmap Grab(){var b=new System.Drawing.Bitmap(WF.SystemInformation.VirtualScreen.Width,WF.SystemInformation.VirtualScreen.Height);using(var g=System.Drawing.Graphics.FromImage(b))g.CopyFromScreen(0,0,0,0,b.Size);return b;}
 static string Diff(System.Drawing.Bitmap a){using var b=Grab();int l=9999,t=9999,r=-1,m=-1,n=0;for(int y=200;y<640;y+=1)for(int x=270;x<1000;x++)if(a.GetPixel(x,y)!=b.GetPixel(x,y)){n++;l=Math.Min(l,x);t=Math.Min(t,y);r=Math.Max(r,x);m=Math.Max(m,y);}return $"{n}px [{l},{t}..{r},{m}]";}
 static void Fg(IntPtr h){keybd_event(0x12,0,0,IntPtr.Zero);keybd_event(0x12,0,2,IntPtr.Zero);SetForegroundWindow(h);Thread.Sleep(300);}
 static IntPtr WaitWin(Func<IntPtr,bool> f){for(int i=0;i<100;i++){IntPtr r=IntPtr.Zero;EnumWindows((h,l)=>{if(IsWindowVisible(h)&&f(h)){r=h;return false;}return true;},IntPtr.Zero);if(r!=IntPtr.Zero)return r;Thread.Sleep(200);}return IntPtr.Zero;}
 delegate bool EP(IntPtr h,IntPtr l);[DllImport("user32")]static extern bool EnumWindows(EP p,IntPtr l);[DllImport("user32")]static extern bool IsWindowVisible(IntPtr h);
 [DllImport("user32")]static extern bool ClientToScreen(IntPtr h,ref PT p);
 static string Chrome(){foreach(var p in new[]{@"C:\Program Files\Google\Chrome\Application\chrome.exe",@"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"})if(File.Exists(p))return p;return null;}
 static Process Browser(string url,string prof)=>Process.Start(Chrome(),"--app="+url+" --user-data-dir="+Path.GetFullPath("prof-"+prof)+" --no-first-run --no-default-browser-check --disable-search-engine-choice-screen --window-position=0,0 --window-size=520,620");

 [STAThread]static int Main(string[] a){SetProcessDpiAwarenessContext((IntPtr)(-4));Directory.CreateDirectory(Dir);
  if(a[0]=="wpf")return Wpf();if(a[0]=="wf")return Wf();
  Log(Environment.OSVersion+" screen "+WF.SystemInformation.VirtualScreen+" "+Chrome());
  new Thread(Watch){IsBackground=true}.Start();
  var ways=new (string,Func<Way>)[]{("real",()=>new Real()),("post",()=>new Post(false)),("post+keys",()=>new Post(true)),("touch",()=>new Synth(2)),("pen",()=>new Synth(3))};
  var me=Environment.ProcessPath;
  Two();
  stop=true;return 0;}

 [DllImport("user32",SetLastError=true)]static extern IntPtr SendMessageTimeoutW(IntPtr h,uint m,IntPtr w,IntPtr l,uint f,uint t,out IntPtr r);
 [DllImport("user32")]static extern IntPtr GetForegroundWindow();
 static void Dbl(int x,int y){var h=WindowFromPoint(new PT{x=x,y=y});var p=new PT{x=x,y=y};ScreenToClient(h,ref p);foreach(var (m,w) in new[]{(0x200u,0),(0x201u,1),(0x202u,0),(0x203u,1),(0x202u,0)}){PostMessageW(h,m,(IntPtr)w,LP(p.x,p.y));Thread.Sleep(25);}}
 static string Act(int x,int y){var h=WindowFromPoint(new PT{x=x,y=y});var root=GetAncestor(h,2);IntPtr r;SendMessageTimeoutW(h,0x21,root,(IntPtr)((0x201<<16)|1),2,200,out r);return Cls(h)+" root "+Cls(root)+" mouseactivate="+r+" fg="+(GetForegroundWindow()==root);}
 static WF.Form sink,shield;static List<string> drops=new();
 static void Two(){var w=new Post(false);
  var ui=new Thread(()=>{sink=new WF.Form{Text="SINK",StartPosition=WF.FormStartPosition.Manual,Left=700,Top=400,Width=300,Height=340,AllowDrop=true,TopMost=true};sink.DragEnter+=(s,e)=>{lock(drops)drops.Add("enter");e.Effect=e.AllowedEffect;};sink.DragDrop+=(s,e)=>{lock(drops)drops.Add("DROP");};
   shield=new WF.Form{FormBorderStyle=WF.FormBorderStyle.None,StartPosition=WF.FormStartPosition.Manual,Left=868,Top=668,Width=64,Height=64,Opacity=0.01,TopMost=true,ShowInTaskbar=false};sink.Show();WF.Application.Run();});ui.SetApartmentState(ApartmentState.STA);ui.Start();ui.IsBackground=true;
  string D(){lock(drops){var t=string.Join(",",drops);drops.Clear();return t;}}
  Browser(new Uri(Path.GetFullPath("probe/page.html")).AbsoluteUri,"a");var h=WaitWin(x=>{var t=Txt(x);return Cls(x).StartsWith("Chrome_Widget")&&(t=="page"||t.StartsWith("L"));});Thread.Sleep(2500);Fg(h);
  var o=new PT();foreach(var c in Kids(h))if(Cls(c)=="Chrome_RenderWidgetHostHWND"){ClientToScreen(c,ref o);break;}SetCursorPos(900,700);Thread.Sleep(200);Seen();
  void R(string n,string extra=""){Thread.Sleep(600);Log($"{n} cursor[{Seen()}] {extra} drops[{D()}] :: {Txt(h)}");}
  Log("=== chrome2");
  Dbl(o.x+100,o.y+100);R("dblclk-msg");
  // real cursor over the same page, resting, then moving
  SetCursorPos(o.x+250,o.y+30);Thread.Sleep(300);Seen();Drag(w,o.x+40,o.y+200,o.x+240,o.y+260);R("drag, real cursor resting on page");
  var j=new Thread(()=>{for(int i=0;i<20;i++){SetCursorPos(o.x+250-i,o.y+30);Thread.Sleep(15);}});j.Start();Drag(w,o.x+40,o.y+200,o.x+240,o.y+260);j.Join();R("drag, real cursor moving");
  SetCursorPos(900,700);Thread.Sleep(300);Seen();
  Click(w,o.x+380,o.y+90);Thread.Sleep(600);var sel=Act(o.x+360,o.y+120);Click(w,o.x+360,o.y+125);R("select",sel);
  Drag(w,o.x+350,o.y+30,o.x+100,o.y+100);R("link drag");
  Drag(w,o.x+350,o.y+160,o.x+100,o.y+100);R("box drag");
  shield.Invoke((Action)(()=>shield.Show()));Fg(h);Thread.Sleep(300);
  Drag(w,o.x+350,o.y+30,o.x+100,o.y+100);R("link drag+shield");Drag(w,o.x+350,o.y+160,o.x+100,o.y+100);R("box drag+shield");Click(w,o.x+100,o.y+100);R("click after");
  shield.Invoke((Action)(()=>shield.Hide()));
  Log("=== winforms2");Process.Start(Environment.ProcessPath,"wf");var f=WaitWin(x=>Txt(x).StartsWith("WF"));Thread.Sleep(1200);
  Log("chrome refront: "+SetForegroundWindow(h)+" "+(GetForegroundWindow()==h));Log("wf front: "+SetForegroundWindow(f)+" "+(GetForegroundWindow()==f));Fg(f);h=f;ClientToScreen(f,ref o);o=new PT();ClientToScreen(f,ref o);Seen();
  Log(Act(o.x+100,o.y+100));Dbl(o.x+100,o.y+100);R("dblclk-msg");
  new Post(true).Let(k=>Drag(k,o.x+40,o.y+200,o.x+240,o.y+260));R("drag+keys");
  Click(w,o.x+380,o.y+120,1);Thread.Sleep(500);var m=WaitWin(x=>Cls(x)=="#32768");RC r;GetWindowRect(m,out r);Log($"menu {r.l},{r.t},{r.r},{r.b} "+Act(r.l+30,r.b-15));Click(w,r.l+30,r.b-15);Thread.Sleep(400);Log("menu still open: "+IsWindowVisible(m));keybd_event(0x1b,0,0,IntPtr.Zero);keybd_event(0x1b,0,2,IntPtr.Zero);R("menu");Click(w,o.x+380,o.y+120);R("sel after menu");
  Log("=== settings");Process.Start(new ProcessStartInfo("ms-settings:"){UseShellExecute=true});var st=WaitWin(x=>Txt(x)=="Settings");Thread.Sleep(5000);if(st!=IntPtr.Zero){MoveWindow(st,0,0,1000,700,true);Thread.Sleep(800);Fg(st);Log(Act(120,300));foreach(var y in new[]{260,300,340,380}){var b=Grab();Click(w,120,y);Thread.Sleep(900);Log("post y"+y+" "+Diff(b));}{var b=Grab();var rr=new Real();Click(rr,120,340);Thread.Sleep(900);Log("real "+Diff(b));}}else Log("no settings window");
  Log("taskbar "+Act(500,755));
 }
 static void Let<T>(this T t,Action<T> a)=>a(t);
 static List<IntPtr> Kids(IntPtr h){var l=new List<IntPtr>();EnumChildWindows(h,(c,_)=>{l.Add(c);return true;},IntPtr.Zero);return l;}
 [DllImport("user32")]static extern bool EnumChildWindows(IntPtr h,EP p,IntPtr l);
 static void Run(string name,Func<Process> start,Func<IntPtr,bool> find,(string,Func<Way>)[] ways,Func<IntPtr,PT> origin){
  Log("=== "+name);start();var h=WaitWin(find);if(h==IntPtr.Zero){Log("no window");Shot(name);return;}Thread.Sleep(2500);Fg(h);var o=origin(h);Log("origin "+o.x+","+o.y+" "+Txt(h));
  foreach(var (n,mk) in ways){Log("-- "+n);var w=mk();
   void Do(string what,Action f){SetCursorPos(900,700);Thread.Sleep(150);Seen();f();Thread.Sleep(500);var moved=Seen();Log($"  {what,-8} cursor[{moved}] :: {Txt(h)}");}
   Do("click",()=>Click(w,o.x+100,o.y+100));Do("dbl",()=>Click(w,o.x+150,o.y+150,0,2));Do("right",()=>Click(w,o.x+200,o.y+60,1));keybd_event(0x1b,0,0,IntPtr.Zero);keybd_event(0x1b,0,2,IntPtr.Zero);Thread.Sleep(200);
   Do("drag",()=>Drag(w,o.x+40,o.y+200,o.x+240,o.y+260));Do("button",()=>Click(w,o.x+390,o.y+50));Do("button2",()=>Click(w,o.x+390,o.y+50));Do("textsel",()=>Drag(w,o.x+325,o.y+125,o.x+440,o.y+128));Do("input",()=>Click(w,o.x+380,o.y+232));
   Do("wheel",()=>w.Wheel(o.x+100,o.y+400,-2));w.End();Shot(name+"-"+n);}
 }
 static void Excalidraw((string,Func<Way>)[] ways){Log("=== excalidraw");Process.Start(Chrome(),"--app=https://excalidraw.com --user-data-dir="+Path.GetFullPath("prof-b")+" --no-first-run --no-default-browser-check --window-position=0,0 --window-size=1020,740");
  var h=WaitWin(x=>Cls(x).StartsWith("Chrome_Widget")&&Txt(x).Contains("xcalidraw"));if(h==IntPtr.Zero){Log("none");Shot("ex");return;}Thread.Sleep(9000);Fg(h);int i=0;
  foreach(var (n,mk) in ways){SetCursorPos(1000,760);var w=mk();Thread.Sleep(200);Seen();Click(w,500,700);Thread.Sleep(300);keybd_event((byte)'R',0,0,IntPtr.Zero);keybd_event((byte)'R',0,2,IntPtr.Zero);Thread.Sleep(300);int x=290+i*140;var before=Grab();Drag(w,x,250,x+100,350+i*40);Thread.Sleep(600);Log(n+" cursor["+Seen()+"] changed "+Diff(before));Shot("ex-"+i+"-"+n);w.End();i++;}}

 static int Wpf(){var app=new W.Application();var log=new List<string>();var win=new W.Window{Title="WPF",Left=0,Top=0,Width=520,Height=620};int n=0,mv=0;void Put(string s){log.Add(s);win.Title="WPF"+(++n)+" "+string.Join(" ",log.TakeLast(14));}
  var c=new WC.Canvas();var area=new WC.Canvas{Width=300,Height=300,Background=W.Media.Brushes.Lavender};c.Children.Add(area);
  area.MouseDown+=(s,e)=>{var p=e.GetPosition(area);Put($"down{e.ChangedButton}{e.ClickCount}{e.ButtonState}@{p.X:0},{p.Y:0}");if(e.ChangedButton==W.Input.MouseButton.Left)Put("cap"+area.CaptureMouse());};
  area.MouseUp+=(s,e)=>{var p=e.GetPosition(area);Put($"up@{p.X:0},{p.Y:0} mv{mv}");mv=0;area.ReleaseMouseCapture();};area.MouseMove+=(s,e)=>{if(e.LeftButton==W.Input.MouseButtonState.Pressed)mv++;};
  var b=new WC.Button{Content="B",Width=150,Height=60};WC.Canvas.SetLeft(b,320);WC.Canvas.SetTop(b,20);b.Click+=(s,e)=>Put("BTN");c.Children.Add(b);
  var t=new WC.TextBox{Text="select this text by dragging",Width=150,Height=30};WC.Canvas.SetLeft(t,320);WC.Canvas.SetTop(t,110);t.SelectionChanged+=(s,e)=>{if(t.SelectionLength>0)Put("sel"+t.SelectionLength);};c.Children.Add(t);
  var i=new WC.TextBox{Width=140,Height=26};WC.Canvas.SetLeft(i,320);WC.Canvas.SetTop(i,220);i.GotKeyboardFocus+=(s,e)=>Put("focus");c.Children.Add(i);
  var sv=new WC.ScrollViewer{Width=480,Height=200,Content=new WC.Border{Height=3000,Background=W.Media.Brushes.Beige}};WC.Canvas.SetTop(sv,320);sv.ScrollChanged+=(s,e)=>{if(e.VerticalChange!=0)Put("scroll"+sv.VerticalOffset);};c.Children.Add(sv);
  win.Content=c;app.Run(win);return 0;}
 static int Wf(){var f=new WF.Form{Text="WF",StartPosition=WF.FormStartPosition.Manual,Left=0,Top=0,Width=520,Height=620};var log=new List<string>();int n=0,mv=0;void Put(string s){log.Add(s);f.Text="WF"+(++n)+" "+string.Join(" ",log.TakeLast(14));}
  var area=new WF.Panel{Width=300,Height=300,BackColor=System.Drawing.Color.Lavender};f.Controls.Add(area);area.MouseDown+=(s,e)=>Put($"down{e.Button}{e.Clicks}@{e.X},{e.Y}");area.MouseUp+=(s,e)=>{Put($"up@{e.X},{e.Y} mv{mv}");mv=0;};area.MouseMove+=(s,e)=>{if(e.Button!=0)mv++;};area.DoubleClick+=(s,e)=>Put("dbl");
  var b=new WF.Button{Text="B",Left=320,Top=20,Width=150,Height=60};b.Click+=(s,e)=>Put("BTN");f.Controls.Add(b);
  var t=new WF.TextBox{Text="select this text by dragging",Left=320,Top=110,Width=150};t.MouseUp+=(s,e)=>Put("sel"+t.SelectionLength);f.Controls.Add(t);var i=new WF.TextBox{Left=320,Top=220,Width=140};i.GotFocus+=(s,e)=>Put("focus");f.Controls.Add(i);
  var r=new WF.RichTextBox{Left=0,Top=320,Width=480,Height=200,Text=string.Join("\n",Enumerable.Range(0,200))};r.VScroll+=(s,e)=>Put("scroll");f.Controls.Add(r);WF.Application.Run(f);return 0;}
}
