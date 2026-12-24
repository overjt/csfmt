
public class Test
{
    public void Foo()
    {
        (Action, Action, Action) tuple = (
            () => { Console.WriteLine(2.997e8); }                             ,        
            () => { Console.WriteLine(6.67e-11); }   ,    
            () => { Console.WriteLine(1.602e-19); }
        );
    }
}