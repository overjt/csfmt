class Program
{
    static void Main()
    {
        using (var f = new Fizz())
        using (var b        // <-- This multiline condition triggers a multiline braces requirement because it's the inner 'using' statement
            = new Buzz())
        {
            return;
        }
    }
}

class Fizz : IDisposable
{
    public void Dispose()
    {
        throw new NotImplementedException();
    }
}

class Buzz : IDisposable
{
    public void Dispose()
    {
        throw new NotImplementedException();
    }
}