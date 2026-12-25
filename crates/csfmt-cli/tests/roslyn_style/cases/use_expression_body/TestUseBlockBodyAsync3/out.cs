using System.Threading.Tasks;

class C
{
    void Goo() 
    {
        async ValueTask Test()
        {
            await Bar();
        }
    }

    Task Bar() { return Task.CompletedTask; }
}