#define test
class Program
{
    static void Main()
    {
#if test
        if (true)
        {
            return;
        }
        else
#endif
            return;
    }
}